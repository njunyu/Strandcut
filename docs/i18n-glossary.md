# 中英术语表（i18n Glossary）

界面文案的术语译法以本表为准。现状：文案表在
`crates/strandcut-app/src/i18n.rs`（每 key 中英同行、
占位符一致性有单测）；下表译法均与该文件现有译文对齐
（2026-12-28 核对）。新术语先在本表登记，再进文案表；
改译法须同步改文案表与本表，并在 PR 中说明。

规则：

- 新 UI 文案中英同步（见 CONTRIBUTING 双语要求）；纯图标
  tooltip 同样双语（名称 + 快捷键）。
- 品牌名 Strandcut、格式名（MP4/H.264/HEVC/AV1/SRT/WebVTT）、
  引擎/模型名（whisper.cpp、Kokoro、DPDFNet、MODNet、
  Real-ESRGAN、vidstab、ONNX Runtime）不翻译。
- 用户自命名的轨道/片段/项目名不翻译；内置轨道名
  （Titles/Subtitles/Track N）按表映射显示，存储名不变。
- CLI 输出与 ffmpeg/libav/操作系统原始错误保留原文
  （未覆盖面，如实）。

## 核心概念

| 中文 | English | 说明 |
|---|---|---|
| 时间线 | Timeline | 剪辑时间轴整体 |
| 轨道 | Track | 如「轨道 2」= Track 2 |
| 标题轨 | Titles（track） | 内置轨道显示名 |
| 字幕轨 | Subtitles（track） | 内置轨道显示名 |
| 片段 | Clip | 时间线上的素材/标题/字幕单元 |
| 素材 | Media | 素材库条目；「导入素材」= Import media |
| 素材库 | Media library | 左侧栏 |
| 属性（栏） | Inspector | 右侧栏 |
| 播放头 | Playhead | 「在播放头添加」= Add at playhead |
| 画布 | Canvas | 时间线宽高/帧率 |
| 导出 | Export | 「导出 MP4」= Export MP4 |
| 代理 | Proxy | 预览代理媒体；「清理代理」= Clear proxies |
| 吸附 | Snapping | 拖动吸附开关 |
| 适应 | Fit | 时间线缩放适应视口 |
| 自动保存 | Autosave | 「恢复自动保存」= Recover autosave |
| 撤销 / 重做 | Undo / Redo | |
| 分割 | Split | 快捷键 S |
| 删除 | Delete | |
| 波纹删除 | Ripple delete | 同轨后续片段左移补齐 |
| 移动 / 裁剪 | Move / Trim | 拖动编辑状态文案 |
| 导入 / 打开 / 保存 / 新建 | Import / Open / Save / New | |
| 播放 / 暂停 | Play / Pause | |
| 未命名 | Untitled | 未保存项目名 |

## P1：关键帧 / 转场 / 特效 / 变速

| 中文 | English | 说明 |
|---|---|---|
| 关键帧 | Keyframes | 属性轨整体；单个标记 ◆ |
| 不透明度 | Opacity | |
| 缩放 | Scale | 关键帧属性；画布缩放语境亦同 |
| X 偏移 / Y 偏移 | Offset X / Offset Y | |
| 音量 | Volume | |
| 速度 | Speed | 关键帧属性名 |
| 变速 | Speed | 检查器变速行；「语速」专指 TTS，勿混 |
| 保调 | Pitch preserved | 变速音频不变调 |
| 转场 | Transition | |
| 交叉淡化 | Crossfade | |
| 淡入淡出 | Dip to black | 直译为「淡至黑」，现有译法为淡入淡出，保持 |
| 特效 | Effects | |
| 亮度 | Brightness | |
| 对比度 | Contrast | |
| 饱和度 | Saturation | |
| 模糊 | Blur | |

## 标题 / 字幕

| 中文 | English | 说明 |
|---|---|---|
| 标题 | Title | 标题片段与编辑行 |
| 字幕 | Subtitle / Subtitles | 单条 Subtitle；轨与集合 Subtitles |
| 字号 | Size | 标题/字幕编辑行 |
| 顶部 / 居中 / 底部 | Top / Center / Bottom | 垂直位置锚点 |
| 烧录（到画面） | Burn into video | 字幕导出模式 |
| 内嵌字幕流 | Embed subtitle stream (mov_text) | |
| 自动字幕 | Auto captions | AI 识别生成字幕；与「字幕」区分 |

## 本地 AI

| 中文 | English | 说明 |
|---|---|---|
| 本地 AI | Local AI | 面板标题后缀，如「AI 配音 — 本地 AI（Kokoro）」 |
| 模型 | Model | 「删除模型」= Delete model |
| 配音 | Voiceover | 「AI 配音」= Voiceover (AI) |
| 音色 | Voice | |
| 语速 | Speed | TTS 语速；与片段「变速」同英文、不同中文，按语境 |
| 降噪 | Denoise | 「降噪强度」= Strength（面板内） |
| 抠图 | Remove background | 直译「去背景」，现有译法为抠图，保持；「抠图质量」= Quality |
| 超分 | Upscale | 「放大倍数」= Scale（超分面板内） |
| 视频稳定 | Stabilize | 「平滑强度」= Smoothing；「边缘处理」= Edges |
| 语音语言 | Speech language | 自动字幕识别语言 |
| 范围 | Scope | 整条时间线 / 选中片段 |
| 识别 | Recognize | 「正在识别语音」= Recognizing speech |

## 导出设置

| 中文 | English | 说明 |
|---|---|---|
| 导出设置 | Export settings | |
| 分辨率 | Resolution | 档位指短边 |
| 跟随画布 | Follow canvas | |
| 编码格式 | Codec | H.264 / HEVC / AV1 |
| 编码器 | Encoder | 「软件编码」= Software |
| 质量 CRF | Quality CRF | CRF 不翻译 |
| 音频码率 | Audio bitrate | |
| 帧率 | Frame rate | |
| 宽度 / 高度 | Width / Height | |
| 预设 / 自定义 | Preset / Custom | |
| 竖屏 / 方形 | Vertical / Square | 画布预设 |
| 匹配首个素材 | Match first media | |

## 通用 UI

| 中文 | English | 说明 |
|---|---|---|
| 语言 | Language | 「跟随系统」= System |
| 就绪 | Ready | 状态栏 |
| 取消 / 关闭 / 应用 | Cancel / Close / Apply | 「应用标题/字幕/画布」= Apply title/subtitle/canvas |
| 放大 / 缩小 | Zoom in / Zoom out | 时间线缩放 |
| 跳到开头 / 跳到结尾 | Go to start / Go to end | 传输条 |
| 未保存的更改 | Unsaved changes | 关窗提示 |

## 新增术语登记流程

1. 在本表对应分类加一行（中文 / English / 说明）。
2. 在 `i18n.rs` 文案表加 key（中英同行、占位符一致）。
3. 若与既有译法冲突，以本表为准并同步修正文案表；
   完整性单测（`table_complete_and_placeholders_match`）
   必须通过。

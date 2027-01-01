# strandcut-ai

本地 AI 引擎与模型管理：自动字幕（whisper.cpp）、TTS
（sherpa-onnx）、降噪/人声伴奏分离（onnxruntime）、抠图、超分、
视频稳定。模型一律由用户确认后下载，引擎/权重许可逐个核实并
登记 NOTICE。

- 相关文档：[docs/ai.md](../../docs/ai.md)、
  [docs/pinned-versions.md](../../docs/pinned-versions.md)
- 测试用 fake 引擎/ffmpeg 脚本（`test_support.rs`），无外网依赖

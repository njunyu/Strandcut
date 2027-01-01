# strandcut-media

媒体探测、解码、代理、时间线缩略图/波形、多轨合成、混音与
示波器。默认经 `ffmpeg` 子进程；`libav` feature 切换为链接式
libav*（真解码预览与逐帧合成，见 ADR-0002 双构建门禁）。

- 合成基线：`examples/compose_bench.rs`（预算由
  `scripts/perf-bench.sh` 在 CI 强制，见 docs/performance.md）
- 解码基线：`examples/decode_bench.rs`（`STRANDCUT_PERF_LIBAV=1`）
- 相关文档：[docs/timeline-media.md](../../docs/timeline-media.md)、
  [docs/color-audio.md](../../docs/color-audio.md)

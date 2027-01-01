# strandcut-export

MP4 导出。默认构建用 `ffmpeg` 子进程拼接；`libav` 构建做多轨
逐帧合成 + libav 编码（进度/取消）。预览与导出 1:1：标题/字幕的
`drawtext` 滤镜必须与 GUI 叠层同参（offset/background，见
AGENTS §6）。

- 子进程参数契约测试在 `src/export_tests.rs`
- 相关文档：[docs/project-format.md](../../docs/project-format.md)

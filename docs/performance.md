# 性能预算（Performance Budgets）

预算基于 2026-12-27/28 在 4 核 AMD EPYC VM（无 GPU、软件解码、
release 构建）上的实测，留约 2 倍余量。数字不可外推到用户机器；
预算的作用是防回归：CI/本地 bench 超标即失败并要求说明。

## 预算表

| 指标 | 实测基线 | 预算（上限） | 测量方式 |
|---|---|---|---|
| 4K 原素材顺序解码（缩至 960 宽 RGBA） | ~18ms/帧（55fps） | 36ms/帧 | decode_bench（libav） |
| 4K 原素材帧精确 seek | ~840ms 平均 | 1700ms | decode_bench（libav） |
| 代理（960x540）顺序解码 | ~0.7ms/帧 | 2ms/帧 | decode_bench（libav） |
| 代理 seek | ~13ms 平均 | 40ms | decode_bench（libav） |
| 双层合成 960x540 | ~5.8–6.5ms/帧 | 13ms/帧 | compose_bench |
| 三特效叠加 960x540 | ~17.9ms/帧 | 36ms/帧 | compose_bench |
| GUI 冷启动到首帧 | 未实测（无真机显示） | 2s（目标，待真机验证） | 手动/后续自动化 |
| 时间线拖动 | 未实测帧率 | 30fps 目标 | 后续帧计时埋点 |

## 运行

```sh
scripts/perf-bench.sh            # 合成素材 + compose_bench（默认构建可跑部分）
STRANDCUT_PERF_LIBAV=1 scripts/perf-bench.sh   # 含 decode_bench（需 libav 环境）
```

脚本输出与预算对照，超标以非零码退出。CI perf job 在
push/PR 上阻断（2027-01-01 起，工程化批 C）：compose_bench 两项
预算（13/36ms）在 ubuntu runner（4 核 EPYC 同类硬件，基线标定
平台）上强制；runner 明显偏慢导致假失败时，按上一条规则在 PR
说明并重标预算，不许静默放宽。本地（如 Windows 开发机）慢于
基线属预期，本地门禁供相对比较。

## 规则

- 改动解码/合成/特效热路径的 PR 必须附 bench 前后数字。
- 预算上调必须在 PR 说明原因并更新本文实测基线，不许静默放宽。
- AI 推理性能（whisper/抠图/超分）见 docs/ai.md 实测，不在本表。

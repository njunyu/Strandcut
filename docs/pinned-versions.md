# 固定版本清单（Pinned versions）

策略（用户 2026-12-29 定）：**全部固定最新稳定版确切版本，
不用 `latest`/`stable` 浮动引用**。升级走显式提交：改本表 +
对应文件，本地验证（双构建测试/clippy/fmt/覆盖率/deny）
后推送；Cargo 与 GitHub Actions 由 Dependabot 周更提 PR
（`.github/dependabot.yml`），合并前过 CI。workflow 文件
不在 snapshot push 权限内，改动同步到
`your_files/strandcut/workflows/` 待用户粘贴。

## CI / Release workflow

| 项 | 固定版本 | 来源/说明 |
|---|---|---|
| Runner（Windows） | `windows-2025` | GitHub 托管镜像标签；镜像内容仍周更，标签是可固定的最细粒度 |
| Runner（Linux） | `ubuntu-24.04` | 同上；FFmpeg dev 为发行版 6.1。26.04 待 apt 包名/FFmpeg 大版本验证后 deliberate 升级 |
| actions/checkout | v7.0.1（SHA `3d3c42e5…`） | 按 commit SHA 钉，注释标版本 |
| actions/upload-artifact | v7.0.2（SHA `cf430e03…`） | 同上 |
| Rust toolchain | 1.101.0 | `rust-toolchain.toml` channel + workflow `rustup toolchain install 1.101.0`；Cargo.toml `rust-version = 1.93` 是 MSRV 下限，不随之浮动 |
| cargo-llvm-cov | 0.9.4 | `cargo install --locked --version`（不用 taiki-e/install-action 浮动标签） |
| cargo-deny | 0.22.3 | 同上 |
| FFmpeg（Windows BtbN） | autobuild-2026-12-26-12-40 / n8.1.4-49-gaa9f7a5289 win64-gpl-shared-8.1 | 钉 autobuild tag（`latest` 曾丢资产 404，2026-12-28） |
| LLVM/libclang（Windows bindgen） | 18.1.8 | 官方 llvm-project release tarball + SHA-256 校验（`22c5907d…`）；runner 自带 clang 20.1.8 解析 intrinsics 头间歇崩 ffmpeg-sys build script（0xc0000409），故降钉 18 并 `BINDGEN_EXTRA_CLANG_ARGS=-D_IMMINTRIN_H` 跳 immintrin.h（本地 Linux 重生成绑定验证不破）；clippy 定向重试保留兜底 |
| FFmpeg（Linux） | ubuntu-24.04 发行版包（6.1） | apt 无确切版本钉，靠 runner 标签固定；libav 绑定按头文件生成，双版本兼容由 CI 双腿验证 |

## Cargo 依赖（本批升级）

| 项 | 固定版本 | 说明 |
|---|---|---|
| cpal | 0.18.2 | `crates/strandcut-app`（libav feature）；0.16→0.18 破坏面 2 处已适配 |
| ort | =2.0.0-rc.15 | `crates/strandcut-ai`，load-dynamic；显式 Environment API。动态加载最低运行时 API 17（ONNX Runtime ≥ 1.17，比 rc.10 的 1.22 更宽） |
| 其余 Cargo 依赖 | Cargo.lock 全量钉 | `--locked` 构建；Dependabot 周更 |

## AI 引擎与模型（用户自备/下载，不随包分发）

| 项 | 固定方式 | 说明 |
|---|---|---|
| 模型文件（whisper ggml×4、Kokoro、DPDFNet、MODNet、Real-ESRGAN、Spleeter 2stems fp16×2、UVR-MDX-NET-Voc_FT） | catalog 内确切 `size_bytes` + SHA-256 | URL 为 HF `resolve/main`，内容由哈希钉死，下载后校验，不符即报错（`crates/strandcut-ai/src/catalog.rs`） |
| whisper.cpp 引擎 | 用户放置；实测版 v1.9.6（docs/ai.md） | 不自动下载；升级实测后更新本表 |
| sherpa-onnx 引擎 | 用户放置（`STRANDCUT_SHERPA_DIR`） | 同上；其 `lib/libonnxruntime` 可兼作 ort 运行时 |
| ONNX Runtime 库 | 用户放置，≥ 1.17 | ort rc.15 动态加载协商；缺失/过旧显式报错 |

## 更新策略

1. Dependabot PR（cargo/actions）：本地或 CI 验证后合并；
   破坏性升级（如 cpal/ort）手动适配、关闭 PR 并说明。
2. 工具链/LLVM/BtbN/runner： deliberate 升级，改本表与
   workflow 同一提交，workflow 副本同步 your_files 待粘贴。
3. 模型哈希变更：必须同步 catalog + NOTICE + CHANGELOG。

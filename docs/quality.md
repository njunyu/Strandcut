# 质量体系：属性测试与模糊测试

本文定义 Strandcut 第二档质量体系中属性测试（property tests）与
解析器模糊测试（fuzzing）的现状、运行方式与后续路径。覆盖率规范
（≥95% 行覆盖、cargo-llvm-cov）见
[CONTRIBUTING.md](../CONTRIBUTING.md) 的覆盖率一节，本文不重复。

现状（如实）：两类测试都是**自写确定性 harness**——固定种子的
xorshift64* 伪随机序列 + 字节变异，跑在 stable 工具链上，
**没有引入任何新依赖**（不用 proptest，不用 cargo-fuzz）。
默认规模按 CI 友好定（每目标 2000 次变异，debug 构建亚秒到
数秒级）；加大迭代靠环境变量，见下文。CI 尚未实跑验证，
本文的命令均为本地实测口径。

## 为什么现在不用 proptest / cargo-fuzz

- **proptest**（MIT OR Apache-2.0，许可没问题）：会带来一棵
  dev 依赖树和种子文件（`proptest-regressions/`）管理。当前
  要守的不变量（undo/redo 往返、序列化往返）用固定种子序列
  已能覆盖，且失败时能精确定位到 seed + step 并在任何机器上
  逐字节复现。等将来需要自动 shrinking（把失败序列自动缩到
  最小反例）时再评估引入；引入时按规矩在 NOTICE 登记 dev
  依赖说明。
- **cargo-fuzz / libFuzzer**：需要 nightly 工具链，覆盖率引导
  的变异效率远高于自写随机变异，但 Windows（本项目优先平台）
  上支持弱。先用 stable 上三平台可跑的变异 harness 守住同一批
  入口，cargo-fuzz 的接入路径见文末。

## 属性测试

位置：`crates/strandcut-core/tests/property.rs`（共享生成器在
`tests/common/mod.rs`）。只用公开 API，不依赖 crate 内部实现。

| 测试 | 不变量 | 规模（默认） |
| --- | --- | --- |
| `property_command_sequence_undo_redo_roundtrip` | 随机合法命令序列（add/remove/move/trim/split/ripple delete/opacity/title/P1/画布/变速/换媒体/批量，含标题、字幕、关键帧、特效、转场）执行后，undo 全部回到初始项目、redo 全部回到终态项目、再 undo 一轮仍回初始，均为深相等 | 40 组种子 × 80 步 |
| `property_command_sequence_from_empty_undo_redo_literal` | 同上，但从空轨道出发，要求字面 `assert_eq`（含 clip 存储顺序）也成立 | 20 组种子 × 80 步 |
| `property_project_json_roundtrip` | 随机项目（1–3 时间线、多轨多片段、含 P1/字幕/标题/导出设置）JSON 序列化→反序列化深相等（紧凑与 pretty 两种） | 500 组种子 |
| `property_subtitle_serialize_parse_roundtrip` | 随机字幕 cue 经 SRT/WebVTT 生成→解析，文本逐字保持、时间保持、再生成为不动点 | 200 组种子 × 双格式 |
| `property_subtitle_sub_millisecond_times_round_to_nearest_ms` | 亚毫秒 cue 时间按格式精度四舍五入到毫秒 | 200 例 × 双格式 |

口径说明：

- **深相等与存储顺序**：clip 在轨道内的存储顺序是插入顺序
  （见 `Track::clips_sorted` 的说明），undo 一个删除是把 clip
  重新 append，顺序不属于文档语义。因此主测试比较前把每轨
  clip 按 id 排序（`common::canonical`），其余每个字段逐字
  比较；空轨道变体则额外要求字面顺序也恢复。两者都过，
  说明顺序差异仅来自「删除后恢复」这一种情形。
- **非法命令注入**：序列中约 5% 的步是故意非法的命令
  （重叠 add、opacity 越界、负时间 move），断言其被拒绝、
  项目不变、不产生 undo 步。
- **字幕容差**：SRT/WebVTT 时间精度为毫秒。生成器用整毫秒
  时间时往返误差只剩浮点表示误差（断言 ≤1ms，实际为 0）；
  亚毫秒时间按四舍五入到最近毫秒，误差 ≤0.5ms，这是格式
  本身的精度上限，不是实现缺陷。解析器按设计剥离的内联样式
  （`<i>`、`{\an8}`、`&amp;` 等）不在往返范围内，由
  `subtitle.rs` 的单元测试覆盖。
- 时间生成量化到 0.25 秒（精确二进制分数），避免浮点尘埃让
  重叠/ripple 判定依赖舍入方向；变速产生的非量化时长仍会
  出现并被后续命令处理。

## 模糊测试

契约统一为**不得 panic**：畸形输入可以被拒绝、跳过或部分
接受，但不能崩溃、挂死，或产出违反基本不变量的结果。

| 测试 | 入口 | 种子与变异 | 额外断言 |
| --- | --- | --- | --- |
| `fuzz_subtitle_parsers_never_panic`（core） | `parse_subtitles` / `parse_srt` / `parse_vtt` / `clean_cue_text` | 合法 SRT/VTT 样本变异（字节翻转、截断、插入 `-->`/`WEBVTT`/超大数字/`inf`/`NaN` 等 token、删/复制切片）；每 16 次喂纯随机字节（lossy UTF-8） | cue 时间有限、≥0、end>start、文本非空、按 start 排序；存活 cue 再序列化→再解析不 panic |
| `fuzz_subtitle_serialize_extreme_times_never_panic`（core） | `serialize_subtitles` | NaN/±inf/负数/1e300/随机 f64 位模式的 cue 时间 | 输出可再解析且 cue 不变量成立 |
| `fuzz_project_json_load_never_panic`（core） | `serde_json::from_str::<Project>` + `load_project`（每 10 次走文件路径，原始字节） | 丰富合法项目 JSON（多时间线、P1、字幕、导出设置）变异，token 含深嵌套括号、`1e999`、未来版本号、未知枚举值 | 解析成功时再序列化不 panic（不要求往返相等：变异可能产生 JSON 无法表示回来的值） |
| `fuzz_mcp_handle_line_never_panic`（mcp） | `Server::handle_line` | 合法 JSON-RPC 行（双时代握手、tools/list、tools/call）变异；长寿 server 跨行保持会话状态，每 500 次换新 server 重走未初始化路径 | 每条发出消息是合法 JSON、带 `jsonrpc:"2.0"`、result/error 恰一；通知可无响应 |

两条刻意的设计：

- **MCP 的 `-32603` 视为 fuzz 失败**。工具调用有
  `catch_unwind` 兜底，工具 panic 会被转成 `-32603` 内部
  错误而不是崩溃——harness 断言永不出现 `-32603`，否则
  fuzz 会把真 panic 藏起来。
- **MCP 种子只用无副作用工具**（`project_new` /
  `project_info` / `title_add` 等），种子不带文件路径、
  token 池不含工具名，保证变异行无法触达读写文件系统的
  工具。将来若要 fuzz 带路径的工具，先给 server 注入临时
  目录沙箱再加种子。

## 运行与加大迭代

```sh
# 默认规模（每目标 2000 次），随常规测试一起跑
cargo test -p strandcut-core -p strandcut-mcp

# 长跑一轮：每目标 10 万次（本机 debug 实测 core 三目标约 36s、
# mcp 约 3s；机器不同会有出入）
STRANDCUT_FUZZ_ITERS=100000 cargo test -p strandcut-core -p strandcut-mcp fuzz_

# release 构建跑得快得多，适合百万级；但 debug 构建有整数
# 溢出检查，更容易暴露 panic，建议两种都跑
STRANDCUT_FUZZ_ITERS=1000000 cargo test --release -p strandcut-core -p strandcut-mcp fuzz_
```

- `STRANDCUT_FUZZ_ITERS` 对每个 fuzz 目标分别计数；设为
  非法值时回退默认 2000。
- 种子固定在各测试文件里（`Rng::new(0x5EED_...)`）。长跑
  只是沿同一种子流走得更远；想换探索方向就改种子常量，
  失败输入会打印在断言信息里（iteration + 原始输入），
  可直接复现。
- 属性测试的规模写在测试里（种子组数），加大就改
  `property.rs` 的种子范围；当前规模 debug 下不到 1 秒。

## 发现 panic 时怎么办

1. 用断言打印的 iteration + 输入复现；必要时手动删减输入
   到最小触发样本。
2. 修根因，不吞错误、不静默降级（与项目既有规矩一致）。
3. 把最小样本加为回归用例：解析器问题放对应模块的单元
   测试或 fuzz 文件里的固定样本测试，命令层问题放
   `command.rs` 单元测试；并在提交说明里写清触发输入。

## 后续路径：接 cargo-fuzz

覆盖率引导变异（libFuzzer）能找到自写随机变异够不着的
深层路径，值得在 CI 建好后接入。预定步骤：

1. `cargo fuzz init` 建 `fuzz/` crate（独立 workspace，
   不进发布产物），三个 target 与现有 harness 一一对应：
   `subtitle_parse`（`parse_subtitles`）、`project_json`
   （`serde_json::from_str::<Project>`）、`mcp_line`
   （`Server::handle_line`，每个输入新建 server 或按行切分
   喂长寿 server）。
2. 语料种子直接复用现有样本：`fuzz_parsers.rs` 的
   SRT/VTT 种子、`random_project` 生成的项目 JSON、
   `fuzz_mcp.rs` 的请求行。现有 harness 的断言（cue
   不变量、消息良构、`-32603` 禁令）原样搬进 target。
3. `cargo-fuzz` / `libfuzzer-sys` 为 MIT OR Apache-2.0，
   dev-only 不随包分发；引入时登记 NOTICE 的 dev 依赖
   说明，并确认 `cargo deny` 配置放行。
4. CI 里用 nightly 在 Linux 上定时长跑（如每夜每目标
   10 分钟），不挂 PR 门禁；崩溃样本自动落盘后按上节
   流程转回归用例。Windows 本地继续用自写 harness。
5. 若将来命令层也要结构化 fuzz（随机命令序列本身），
   再评估 `arbitrary` crate 生成 `Command`，或引入
   proptest 换取 shrinking；两者都按新依赖规矩核许可、
   登记 NOTICE。

## 覆盖率（2026-12-28 实测）

目标 ≥95% 行覆盖（cargo-llvm-cov），门禁为棘轮：下限只升不降。
排除清单仅两项入口文件（app 的 Slint 接线 main.rs、cli 的薄
main.rs shim），逐条理由见 `scripts/coverage.sh` 头注释；
业务代码不排除。libav-only 模块在默认构建中被 cfg 掉而非排除，
用 `STRANDCUT_COVERAGE_LIBAV=1 scripts/coverage.sh` 单独测。

| 口径 | 首次基线 | 现在 |
|---|---|---|
| 全量（无排除） | 61.16% | — |
| 排除入口后 | 73.4% | **96.09%** |

分 crate（排除入口后）：ai 92.3%、app 98.4%、cli 95.5%、
core 98.7%、export 98.2%、mcp 97.0%、media 98.4%。
（94.04% 后补 core/export 校验与字体编码器错误、mcp/cli
参数与文件系统错误、app/session 边界与 ai 假引擎故障注入
达标，排除清单未变。）剩余未覆盖主要是需真实模型 +
ONNX Runtime 的 matte/upscale 推理成功路径（由环境门控
e2e 覆盖，hermetic 单测不可达）与 Windows/macOS cfg
分支。门禁下限现设 95%。

## 其他第二档体系

- 性能预算：[performance.md](performance.md) + `scripts/perf-bench.sh`
- 视觉回归：`scripts/visual-regression.sh`（Xvfb 16 个固定场景
  × 中英截图 vs `docs/visual-baseline/`：编辑器、首页、设置
  五类目、人声分离面板，容差统一 0.5% 像素；字体经
  `STRANDCUT_FONT_FAMILY` 钉死消除跨机拉丁字体漂移，黑帧
  有限重试吸收首帧延迟，详见脚本头注释）
- 组件状态基线：`tests/gallery_snapshots.rs`（feature
  `ui-gallery`）用 Slint 软件渲染器离屏渲染 `ui/gallery-snapshot.slint`
  并比对 `docs/gallery-baseline/`（rest/hover/pressed/focus，
  固定内置 Bitstream Vera 字体，无需 Xvfb；`scripts/gallery-regression.sh`
  包装，CI `gallery` 作业）
- 无障碍：[accessibility.md](accessibility.md)（键盘清单、缺口分级；
  对比度门禁与生成表见 [design-tokens.md](design-tokens.md)，
  `tests/ui_contract.rs` 机械校验）
- 日志与诊断：结构化 JSON-lines 本地日志（轮转上限 1MB×3）、
  panic 记录、`strandcut diagnostics` 导出；无遥测，见
  [privacy.md](privacy.md)
- 供应链：`cargo deny check`（deny.toml）+ `scripts/sbom.sh`
  生成 CycloneDX SBOM
- 分层依赖（批次 6）：`scripts/check-layers.sh` 读
  `cargo metadata` 校验 workspace crate 依赖只向下
  （core < media/ai < export < app/mcp < cli），违规边
  逐条打印并 exit 1；已用毒化 metadata 自测可抓
  `strandcut-core -> strandcut-app`。CI supply-chain job
  同步跑该脚本与 `scripts/check-ui-tokens.sh`（主题
  token 门）——workflow 改动待用户粘贴后在 CI 生效。
- Golden 帧对拍（批次 6）：`strandcut-media` compose
  测试把 64×48 渐变帧过 Grade+Curves+Wheels+HSL+
  Vignette 效果链再合成，FNV-1a 64 哈希与记录值对拍
  （随 `cargo test` 跑）；像素数学有意变更时必须同步
  更新哈希并在 CHANGELOG 说明。

## CI 已知间歇失败（2026-12-28 记录，根因已确认）

`test-libav (windows-2025)` 的 Clippy 步骤间歇失败
（约 2–3 分钟快速 exit 1；同一代码在其它 runner 上
同步骤成功约 4 分 41 秒；成功与失败交替，与提交内容
无关）。根因（2026-12-28 确认）：ffmpeg-sys-the-third
的 build script 在 Windows 上崩溃，退出码 `0xc0000409`
（STATUS_STACK_BUFFER_OVERRUN），发生在 bindgen/
libclang 阶段、任何 lint 运行之前——不是代码问题，
是 runner 上 LLVM/libclang 环境的间歇故障。

处置（批次 6）：ci.yml 的 libav Clippy 步骤加定向
重试——失败且日志含 `0xc0000409`/
`STATUS_STACK_BUFFER_OVERRUN` 签名时最多重试 3 次，
真实 clippy 失败立即红，不删 job、不掩盖问题。

根因细化与持续化解决（批次 7，2026-12-29）：runner
镜像自带 clang 20.1.8 太新，bindgen 解析 intrinsics
头时崩。ci.yml/release.yml 的 Windows 腿改钉官方
LLVM 18.1.8（release tarball + SHA-256 校验，
`LIBCLANG_PATH` 指向它），叠加
`BINDGEN_EXTRA_CLANG_ARGS=-D_IMMINTRIN_H` 跳
immintrin.h（本地 Linux 强制重生成 ffmpeg-sys 绑定
验证不破；Windows 实跑待粘贴后 CI 验证），定向重试
保留兜底。全仓版本固定清单见 docs/pinned-versions.md。
workflow 文件不在 snapshot push 权限内：本地
`.github/workflows/` 与 `your_files` 副本已同步改好，
待用户粘贴后生效；粘贴前该间歇失败仍可能出现，
重跑即可。

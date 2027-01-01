# 功能完整性审计（2026-12-28，Windows 真机反馈后）

逐项对照 README/docs 功能清单与代码/打包实际。结论：无假按钮
（app.slint 60 个 callback 全部在 main.rs 接线）；缺失集中在
Windows 打包层与已知未做项。

2026-12-29 入口去重批4 复核：app.slint callback 已增至
152 个，逐个核对全部在 main.rs 有 `on_<name>` 接线（无
死回调），且已固化为守卫测试
`crates/strandcut-app/tests/single_entry_guard.rs`（同
测试另断言同一回调不在 ui/ 多处绑定、入口归属表覆盖
全部 85 条注册表命令，含 2026-12-29 音频分离 ai.separate_clip）；MCP 工具已增至 36 个。下表为
2026-12-28 审计原文，状态以各行更新为准。

> 2027-01-02 复核：tooltip 已改用 Slint 1.19 内置 `Tooltip` 元素
> （早期 `PopupWindow` 实现已移除，不再有吞点击问题）；
> `cargo test --workspace` 已恢复全绿（修复若干陈旧测试）；
> Windows 打包/安装器/签名等条目仍为待处理事项，未验证项保留。
> 组件与文档现状见 [ui-layout.md](ui-layout.md)、
> [component-engineering.md](component-engineering.md)。

| 项 | 现状 | 根因 | 修法 | 优先级 |
|---|---|---|---|---|
| GUI 终端窗口 | 已修待复测 | exe 为 console 子系统 | `windows_subsystem="windows"`（release） | P0 |
| 播放暂停首击无效 | 已改用内置 Tooltip（历史根因：自绘 PopupWindow 吞点击） | — | `PopupWindow` 已移除；内置 `Tooltip` 指针输入透传 | P0 关闭 |
| exe 图标 | 已修待复测 | 未嵌入 .ico | winresource + packaging/windows/strandcut.ico | P1 |
| 滑杆默认值可读性 | 已修 | 缩放 1.0 在 0.1–3 位于 31% 易误读；无数值 | 加 value-label；滑杆双向绑定 | P1 |
| AI 六项入口 | 齐全 | — | 自动字幕/TTS/降噪/抠图/超分/防抖入口均在素材库；引擎 beside-exe 发现（whisper-cli.exe、sherpa-*.exe、onnxruntime.dll 均打包）；模型需用户下载确认 | — |
| 导出/字幕/转场/关键帧/变速/画布 | 齐全 | — | 入口与接线核对无缺；libav 包全功能 | — |
| MCP | 齐全 | — | strandcut.exe mcp，31 工具；Windows 客户端互通未验 | P2 |
| 文件关联 | 缺失 | zip 无 installer | 手动「打开方式」；installer 阶段注册 | P2 |
| 签名/SmartScreen | 缺失 | 未定案 | OV/EV/Azure Trusted Signing 待用户定 | P1 |
| installer | 缺失 | 便携 zip 起步 | NSIS/MSI 评估 | P2 |
| Windows ARM64 | 缺失 | 未打包 | 后续 | P3 |
| 拖拽边缘自动滚动/曲线编辑器/easing 选择/字幕样式 GUI/硬件解码/GPU AI/wgpu 合成 | 未做 | 已知限制（README/docs 已记） | 按路线排期 | P2-P3 |
| 轨道/素材库创建不进撤销栈 | 已知限制 | 命令层未覆盖 | 后续 | P2 |
| 中文字幕识别/真机声卡同步 | 未验证 | 无样本/真机刚通 | 用户复测反馈 | P1 |

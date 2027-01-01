# strandcut-app

Slint 桌面 GUI 壳层。组件工程化基线：`ui/tokens.json` 单源生成
theme.slint、`ui/components/manifest.json` 组件契约、行为测试与
像素基线（见 `tests/`），详见 AGENTS §3–§5 与 docs/ui-components.md。

- 运行：`cargo run -p strandcut-app --features libav`（env 见 AGENTS §2）
- 组件状态画廊（dev-only）：
  `cargo run -p strandcut-app --features ui-gallery --bin strandcut-ui-gallery`
- 常用守卫：`cargo test -p strandcut-app`（component_guard /
  single_entry_guard / ui_contract / component_behavior /
  gallery_snapshots）

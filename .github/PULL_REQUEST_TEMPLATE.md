<!-- PR 模板（待建仓后生效）。提交规范见 CONTRIBUTING.md。 -->

## 变更说明（What & why）

<!-- 做了什么、为什么。关联 Issue：Closes #NNN -->

## 验证方式（Verification）

<!-- 实际跑过的命令与结果；没跑的不要勾。 -->

- [ ] `cargo test --workspace`（默认构建）
- [ ] `cargo test --workspace --features libav`（libav 构建；无开发库环境时说明）
- [ ] `cargo clippy --workspace --all-targets [--features libav] -- -D warnings`
- [ ] `cargo fmt --all --check`
- [ ] `scripts/check-ui-tokens.sh`（改了 `.slint` 时）
- [ ] UI 改动附中英双语截图

## 未验证项（Not verified）

<!-- 如实列：Windows 实机 / CI / 真机声卡 / 引擎打包等未覆盖面。没有则写「无」。 -->

## 规范自查（Checklist）

- [ ] 提交信息 Conventional Commits 风格，含 `Signed-off-by`（DCO 草案，见 CONTRIBUTING）
- [ ] 新 UI 文案中英同步，术语与 docs/i18n-glossary.md 一致
- [ ] 新第三方件（crate/图标/模型/引擎）已核实许可并登记 NOTICE，`deny.toml` 白名单同步
- [ ] AI 模型仍为用户确认后下载 + SHA-256，不进仓库不打包
- [ ] 不静默降级：不支持的构建/能力明确报错
- [ ] 覆盖率不低于基线；新增覆盖率排除项逐条说明理由（业务代码不许排除）
- [ ] 涉及协议/格式兼容的变更已更新 docs/mcp.md / docs/mcp-versioning.md 或新增 ADR

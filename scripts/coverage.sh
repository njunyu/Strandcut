#!/usr/bin/env bash
# Line-coverage gate (docs/quality.md, CONTRIBUTING.md).
#
# Target: >=95% line coverage. The gate is a ratchet: it fails when
# coverage drops below the recorded baseline floor and the floor is
# raised as coverage improves, until it reaches the 95% target.
#
# Exclusions (each justified; business logic is never excluded):
#   - crates/strandcut-app/src/main.rs — Slint GUI wiring: window
#     creation and callback registration. Verified by the Xvfb
#     screenshot pass + visual regression, not unit tests. All
#     testable logic lives in session/drag/geometry/i18n/etc.
#   - Engineering batch A/B (巨石拆分) moved the same main.rs GUI
#     binding domains into modules — same nature, same exclusion:
#     crates/strandcut-app/src/wiring/ (per-pane callback wiring)
#     and the root-level domain files settings_ui.rs, refresh_view.rs,
#     pointer.rs, color_audio.rs, editor.rs, ai_panel.rs, media.rs,
#     commands.rs, panels.rs, preview_view.rs, transport.rs,
#     workspace.rs, ui_window.rs. These register Slint callbacks /
#     read UI properties and are exercised by the visual-regression
#     pass instead of headless tests. Tighten later by driving the
#     headless test harness against these domains and shrinking the
#     list (see docs/component-engineering.md).
#   - crates/strandcut-ai/src/ort_glue.rs — `ort` load-dynamic
#     platform glue: the only place touching the user-supplied
#     onnxruntime DLL and downloaded ONNX model files. CI has
#     neither, so these lines are inherently untestable; every
#     surrounding stage (tiling, feathering, resize, ffmpeg IO,
#     validation, cancellation) is injected via `*_with` and
#     unit-tested in upscale.rs / matte/.
#   - crates/strandcut-cli/src/main.rs — thin binary shim delegating
#     to strandcut_cli::main_entry (the logic is in lib.rs, tested).
#   - Slint-generated code — not present in the report (build dir).
#   - libav-only modules in the default build are cfg'd out, not
#     excluded; measure them with STRANDCUT_COVERAGE_LIBAV=1.
#
# Usage:
#   scripts/coverage.sh                 # measure + gate (default build)
#   COVERAGE_FLOOR=95 scripts/coverage.sh
#   STRANDCUT_COVERAGE_LIBAV=1 scripts/coverage.sh
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."

if ! cargo llvm-cov --version >/dev/null 2>&1; then
  echo "cargo-llvm-cov not installed: cargo install cargo-llvm-cov --locked" >&2
  echo "and: rustup component add llvm-tools-preview" >&2
  exit 2
fi

# Ratchet floor, percent. Raise as coverage improves; target 95.
FLOOR="${COVERAGE_FLOOR:-95}"

FEATURES=()
if [ "${STRANDCUT_COVERAGE_LIBAV:-0}" = "1" ]; then
  FEATURES=(--features libav)
fi

cargo llvm-cov --workspace "${FEATURES[@]}" \
  --ignore-filename-regex 'crates/strandcut-(app|cli)/src/main\.rs|crates/strandcut-ai/src/ort_glue\.rs|crates/strandcut-app/src/wiring/|crates/strandcut-app/src/(settings_ui|refresh_view|pointer|color_audio|editor|ai_panel|media|commands|panels|preview_view|transport|workspace|ui_window)\.rs' \
  --summary-only --fail-under-lines "$FLOOR"
echo "coverage gate passed (floor ${FLOOR}%, target 95%)"

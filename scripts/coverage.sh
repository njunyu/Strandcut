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
  --ignore-filename-regex 'crates/strandcut-(app|cli)/src/main\.rs' \
  --summary-only --fail-under-lines "$FLOOR"
echo "coverage gate passed (floor ${FLOOR}%, target 95%)"

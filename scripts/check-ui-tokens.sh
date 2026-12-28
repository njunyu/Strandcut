#!/bin/sh
# UI token gate: no color literals outside ui/theme.slint.
# Hex colors and named colors must go through Theme tokens
# (docs/ui-components.md). `transparent` is allowed.
set -eu
cd "$(dirname "$0")/.."
UI=crates/strandcut-app/ui
fail=0
hits=$(grep -rnE '#[0-9a-fA-F]{3,8}\b' "$UI" --include='*.slint' | grep -v "$UI/theme.slint" || true)
if [ -n "$hits" ]; then
    echo "hardcoded hex colors outside theme.slint:" >&2
    echo "$hits" >&2
    fail=1
fi
hits=$(grep -rnE ':\s*(white|black|red|green|blue|gray|grey|yellow|orange|purple|pink|brown|cyan|magenta)\s*;' \
    "$UI" --include='*.slint' | grep -v "$UI/theme.slint" || true)
if [ -n "$hits" ]; then
    echo "named colors outside theme.slint:" >&2
    echo "$hits" >&2
    fail=1
fi
if [ "$fail" -eq 0 ]; then
    echo "ui tokens ok: no color literals outside theme.slint"
fi
exit "$fail"

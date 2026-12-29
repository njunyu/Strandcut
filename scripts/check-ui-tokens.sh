#!/bin/sh
# UI token gate: no color literals outside ui/theme.slint.
# Hex colors and named colors must go through Theme tokens
# (docs/ui-components.md). `transparent` is allowed.
# Only files reachable from app.slint through relative
# imports are scanned: an unreferenced leftover file
# (snapshot pushes cannot delete files) is not part of
# the UI (same rule as check-single-entry.sh / CI #78).
set -eu
cd "$(dirname "$0")/.."
python3 - <<'PYEOF'
import os
import re
import sys

UI = "crates/strandcut-app/ui"
reachable = set()
stack = [UI + "/app.slint"]
while stack:
    path = os.path.normpath(stack.pop())
    if path in reachable:
        continue
    reachable.add(path)
    for line in open(path):
        line = line.strip()
        if line.startswith("import"):
            m = re.search(r'"([^"]+\.slint)"', line)
            if m and m.group(1) != "std-widgets.slint":
                stack.append(os.path.join(os.path.dirname(path), m.group(1)))

hex_re = re.compile(r"#[0-9a-fA-F]{3,8}\b")
named_re = re.compile(
    r":\s*(white|black|red|green|blue|gray|grey|yellow|orange|purple|pink|brown|cyan|magenta)\s*;"
)
fail = 0
for path in sorted(reachable):
    if path == UI + "/theme.slint":
        continue
    for number, line in enumerate(open(path), 1):
        if hex_re.search(line):
            print(f"hardcoded hex color outside theme.slint: {path}:{number}:{line.strip()}",
                  file=sys.stderr)
            fail = 1
        if named_re.search(line):
            print(f"named color outside theme.slint: {path}:{number}:{line.strip()}",
                  file=sys.stderr)
            fail = 1
if not fail:
    print("ui tokens ok: no color literals outside theme.slint")
sys.exit(fail)
PYEOF

#!/usr/bin/env bash
# Visual regression: render the GUI under Xvfb in a fixed scene
# (empty project, 1280x800) in zh + en, screenshot via ffmpeg
# x11grab, and compare against docs/visual-baseline/{zh,en}.png.
#
#   scripts/visual-regression.sh            # compare (CI/local gate)
#   scripts/visual-regression.sh --update   # regenerate baselines
#
# Tolerance: a pixel counts as different when any channel differs by
# >16. zh fails above 0.5% differing pixels; en above 4%: measured on
# GitHub's ubuntu runner (2026-12-28) the en shot differs 3.51% from
# the locally generated baseline purely from Latin font rendering
# (zh matched 0.0000%, same layout/colors), while a blank/broken GUI
# differs ~57%. 4% therefore still catches layout/blank regressions
# without flagging cross-machine font drift. Revisit if baselines are
# regenerated on the runner image.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."

APP="${STRANDCUT_APP_BIN:-target/debug/strandcut-app}"
if [ ! -x "$APP" ]; then
  cargo build -q -p strandcut-app
fi
mkdir -p docs/visual-baseline /tmp/strandcut-visual
# Fixed empty-project scene.
printf '{"format_version":1,"name":"visual-regression","media":[],"timelines":[{"id":1,"name":"Timeline 1","width":1920,"height":1080,"fps":30.0,"tracks":[{"id":2,"name":"Track 1","visible":true,"muted":false,"clips":[]}]}],"active_timeline_id":1,"next_id":3}' \
  > /tmp/strandcut-visual/scene.strandcut.json

shoot() {
  local lang="$1" lc="$2" out="$3"
  Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
  local xvfb_pid=$!
  sleep 1
  DISPLAY=:99 LC_ALL="$lc" LANG="$lc" XDG_CONFIG_HOME=/tmp/strandcut-visual/config \
    XDG_DATA_HOME=/tmp/strandcut-visual/data \
    "$APP" /tmp/strandcut-visual/scene.strandcut.json >"/tmp/strandcut-visual/app-$lang.log" 2>&1 &
  local app_pid=$!
  sleep 4
  if ! kill -0 "$app_pid" 2>/dev/null; then
    echo "$lang: app exited early:" >&2; cat "/tmp/strandcut-visual/app-$lang.log" >&2
  fi
  ffmpeg -y -v error -f x11grab -video_size 1280x800 -i :99 -frames:v 1 "$out"
  kill "$app_pid" "$xvfb_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  wait "$xvfb_pid" 2>/dev/null || true
}

fail=0
UPDATE=0
[ "${1:-}" = "--update" ] && UPDATE=1
for spec in "zh zh_CN.UTF-8" "en en_US.UTF-8"; do
  set -- $spec
  lang="$1"; lc="$2"
  shot="/tmp/strandcut-visual/$lang.png"
  shoot "$lang" "$lc" "$shot"
  if [ "$UPDATE" = "1" ]; then
    cp "$shot" "docs/visual-baseline/$lang.png"
    base64 -w76 "$shot" > "docs/visual-baseline/$lang.png.b64"
    echo "baseline updated: docs/visual-baseline/$lang.png (+ .b64)"
    continue
  fi
  baseline="docs/visual-baseline/$lang.png"
  if [ ! -f "$baseline" ] && [ -f "$baseline.b64" ]; then
    # Baseline PNGs are also kept base64-encoded so text-only
    # snapshot pushes still carry them.
    baseline="/tmp/strandcut-visual/$lang-baseline.png"
    base64 -d "docs/visual-baseline/$lang.png.b64" > "$baseline"
  fi
  if [ ! -f "$baseline" ]; then
    echo "missing baseline docs/visual-baseline/$lang.png (run with --update)" >&2
    fail=1
    continue
  fi
  python3 - "$shot" "$baseline" "$lang" <<'PY' || fail=1
import sys
from PIL import Image

shot = Image.open(sys.argv[1]).convert("RGB")
base = Image.open(sys.argv[2]).convert("RGB")
lang = sys.argv[3]
if shot.size != base.size:
    print(f"{lang}: size {shot.size} != baseline {base.size}")
    sys.exit(1)
sp, bp = shot.load(), base.load()
diff = 0
for y in range(shot.height):
    for x in range(shot.width):
        a, b = sp[x, y], bp[x, y]
        if max(abs(a[0]-b[0]), abs(a[1]-b[1]), abs(a[2]-b[2])) > 16:
            diff += 1
ratio = diff / (shot.width * shot.height)
# Diagnostics: distinguish blank/offset window from font drift.
px = list(shot.getdata())
mean = tuple(sum(c[i] for c in px[::997]) // len(px[::997]) for i in range(3))
nonblack = sum(1 for c in px[::101] if max(c) > 16) / len(px[::101])
tol = 0.04 if lang == "en" else 0.005
print(f"{lang}: differing pixels {diff} ({ratio:.4%}), tolerance {tol:.1%} shot_mean={mean} nonblack={nonblack:.3f} corners={sp[0,0]},{sp[shot.width-1,0]},{sp[0,shot.height-1]}")
sys.exit(1 if ratio > tol else 0)
PY
done
exit "$fail"

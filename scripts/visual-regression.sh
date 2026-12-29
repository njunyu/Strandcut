#!/usr/bin/env bash
# Visual regression: render the GUI under Xvfb in a fixed scene
# (empty project, 1280x800) in zh + en, screenshot via ffmpeg
# x11grab, and compare against docs/visual-baseline/{zh,en}.png.
#
#   scripts/visual-regression.sh            # compare (CI/local gate)
#   scripts/visual-regression.sh --update   # regenerate baselines
#
# Tolerance: a pixel counts as different when any channel differs by
# >16; both languages fail above 0.5% differing pixels (a blank or
# broken GUI differs ~57%). The font is pinned via
# STRANDCUT_FONT_FAMILY="DejaVu Sans" (installed in CI via
# fonts-dejavu-core; CJK falls back to Noto Sans CJK) for both
# local and CI runs. Root cause of the 2026-12-28 en failure:
# unpinned, the local baseline rendered the locally installed
# Latin font while the ubuntu runner rendered DejaVu Sans —
# 3.51% differing pixels, rising to 4.2825% (43853 px) once
# batch 5 added more English UI text, while zh matched 0.0000%
# (CJK glyphs came from Noto CJK on both sides). Reproduced
# locally by hiding the local Latin fonts: exactly 43853 px.
# Pinning removes the drift instead of widening the tolerance.
# (FONTCONFIG_FILE does not work: Slint/fontdb ignores it.)
#
# Black-frame retry (CI #71, 2026-12-29): zh intermittently
# captured a fully black frame (shot_mean=(0,0,0),
# nonblack=0.000, 64.13% differing) while en in the same run
# matched 0.0000% — the app's first frame had not rendered yet
# when the single fixed-delay screenshot was taken. shoot()
# therefore checks each capture and re-grabs while it is black,
# and relaunches the app if it exited early or stayed black.
# Explicit limits: MAX_LAUNCHES=3 launches per language, each
# with MAX_GRABS_PER_LAUNCH=4 grabs (initial grab after 4s,
# then up to 3 re-grabs 2s apart) — ~36s worst case per
# language. If the frame is still black at the limit, the
# black shot is kept and the comparison fails as before — the
# retry absorbs render/startup latency only; it does not widen
# the 0.5% tolerance or mask a genuinely blank/broken GUI.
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

# A capture counts as black when <0.1% of sampled pixels have any
# channel >16 (a rendered GUI measures nonblack ~0.64; the CI #71
# black frame measured 0.000).
is_black() {
  python3 - "$1" <<'PY'
import sys
from PIL import Image

px = list(Image.open(sys.argv[1]).convert("RGB").getdata())
sample = px[::101]
nonblack = sum(1 for c in sample if max(c) > 16) / len(sample)
sys.exit(0 if nonblack < 0.001 else 1)
PY
}

# Explicit retry limits (see header): 3 launches per language,
# 4 grabs per launch. Still black at the limit = shot kept,
# comparison fails; nothing is masked.
MAX_LAUNCHES=3
MAX_GRABS_PER_LAUNCH=4
# One launch: returns 0 on a non-black capture, 1 if the app
# exited early or every grab stayed black.
shoot_once() {
  local lang="$1" lc="$2" out="$3" launch="$4"
  Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
  local xvfb_pid=$!
  sleep 1
  DISPLAY=:99 LC_ALL="$lc" LANG="$lc" STRANDCUT_FONT_FAMILY="DejaVu Sans" XDG_CONFIG_HOME=/tmp/strandcut-visual/config \
    XDG_DATA_HOME=/tmp/strandcut-visual/data \
    "$APP" /tmp/strandcut-visual/scene.strandcut.json >"/tmp/strandcut-visual/app-$lang.log" 2>&1 &
  local app_pid=$!
  sleep 4
  local ok=1 grab=1
  while :; do
    if ! kill -0 "$app_pid" 2>/dev/null; then
      echo "$lang: app exited early (launch $launch/$MAX_LAUNCHES):" >&2
      cat "/tmp/strandcut-visual/app-$lang.log" >&2
      # Still capture whatever is on screen (black) so a stale
      # shot from a previous language/launch is never compared.
      ffmpeg -y -v error -f x11grab -video_size 1280x800 -i :99 -frames:v 1 "$out" || true
      break
    fi
    ffmpeg -y -v error -f x11grab -video_size 1280x800 -i :99 -frames:v 1 "$out"
    if ! is_black "$out"; then
      if [ "$launch" -gt 1 ] || [ "$grab" -gt 1 ]; then
        echo "$lang: non-black frame on launch $launch/$MAX_LAUNCHES grab $grab/$MAX_GRABS_PER_LAUNCH"
      fi
      ok=0
      break
    fi
    if [ "$grab" -ge "$MAX_GRABS_PER_LAUNCH" ]; then
      echo "$lang: still black after $MAX_GRABS_PER_LAUNCH grabs (launch $launch/$MAX_LAUNCHES)"
      break
    fi
    echo "$lang: black frame (launch $launch/$MAX_LAUNCHES grab $grab/$MAX_GRABS_PER_LAUNCH), waiting 2s and re-grabbing"
    grab=$((grab + 1))
    sleep 2
  done
  kill "$app_pid" "$xvfb_pid" 2>/dev/null || true
  wait "$app_pid" 2>/dev/null || true
  wait "$xvfb_pid" 2>/dev/null || true
  return "$ok"
}
shoot() {
  local lang="$1" lc="$2" out="$3" launch=1
  while :; do
    if shoot_once "$lang" "$lc" "$out" "$launch"; then
      return 0
    fi
    if [ "$launch" -ge "$MAX_LAUNCHES" ]; then
      echo "$lang: still black after $MAX_LAUNCHES launches (retry limit); keeping shot, comparison will fail" >&2
      return 0
    fi
    launch=$((launch + 1))
    echo "$lang: relaunching app (launch $launch/$MAX_LAUNCHES)"
    sleep 1
  done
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
tol = 0.005
print(f"{lang}: differing pixels {diff} ({ratio:.4%}), tolerance {tol:.1%} shot_mean={mean} nonblack={nonblack:.3f} corners={sp[0,0]},{sp[shot.width-1,0]},{sp[0,shot.height-1]}")
sys.exit(1 if ratio > tol else 0)
PY
done
exit "$fail"

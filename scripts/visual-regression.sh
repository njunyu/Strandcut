#!/usr/bin/env bash
# Visual regression: render the GUI under Xvfb in fixed scenes
# (1280x800) in zh + en, screenshot via ffmpeg x11grab, and
# compare against docs/visual-baseline/:
#   {zh,en}.png       editor, empty project (argv open)
#   settings-{zh,en}.png settings full page (general
#                     category), entered at startup via
#                     STRANDCUT_OPEN_SETTINGS with a fresh
#                     config (default category/prefs)
#   settings-models-{zh,en}.png settings transcriber cards
#                     (batch 2): fresh config/data, so no
#                     model is installed, Base is the
#                     preselected tier, and the whisper-cli
#                     engine-missing note shows (CI installs
#                     no AI engines; a machine with whisper-cli
#                     on PATH would render without the note)
#   settings-automation-{zh,en}.png settings automation
#                     (batch 3): fresh config, so the MCP
#                     HTTP server is off, no token exists,
#                     port 7420 — fully deterministic
#   settings-version-{zh,en}.png settings version
#                     (batch 4): fresh config, update check
#                     never run this session (manual only,
#                     so no network in the scene)
#   settings-about-{zh,en}.png settings about (batch 4):
#                     system-info rows. FFmpeg version and
#                     thread count are machine facts and
#                     may differ between the baseline host
#                     and CI; that is two text rows, far
#                     inside the 0.5% tolerance (the gate
#                     is not widened for it)
#   home-{zh,en}.png  home page, fake recent list injected via
#                     STRANDCUT_HOME_FIXTURE (no argv): 4 cards
#                     covering cover / placeholder / missing
#                     states. Cover media are solid-colour
#                     clips generated below, so the extracted
#                     cover is a flat colour — stable across
#                     ffmpeg versions within tolerance.
#                     Relative times are generated against the
#                     run's clock in wide buckets (2h / 3d) plus
#                     one fixed old date, so the rendered text
#                     is identical on every run.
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

# Home fixture: fake recent-projects.json + the project/media
# files it points at. The "missing" entry's project file is
# deliberately never created. Cover clips are solid colour
# (see header). Timestamps: now-2h and now-3d land in wide
# relative-time buckets; the third is a fixed 2025-06-15 date.
mkdir -p /tmp/strandcut-visual/projects /tmp/strandcut-visual/media
for name in launch travel vertical; do
  printf '{}' > "/tmp/strandcut-visual/projects/$name.strandcut.json"
done
rm -f /tmp/strandcut-visual/projects/podcast.strandcut.json
ffmpeg -y -v error -f lavfi -i color=c=0x2e6f8e:size=640x360:rate=30:duration=3 \
  -c:v libx264 -pix_fmt yuv420p /tmp/strandcut-visual/media/launch.mp4
ffmpeg -y -v error -f lavfi -i color=c=0x8e5a2e:size=640x360:rate=30:duration=3 \
  -c:v libx264 -pix_fmt yuv420p /tmp/strandcut-visual/media/travel.mp4
python3 - <<'PY'
import json, time

now = int(time.time())
base = "/tmp/strandcut-visual"
entries = [
    {
        "path": f"{base}/projects/launch.strandcut.json",
        "name": "Launch Film",
        "last_opened_unix": now - 2 * 3600,
        "canvas_width": 1920,
        "canvas_height": 1080,
        "duration_secs": 46.2,
        "cover": {"media_path": f"{base}/media/launch.mp4", "source_time_secs": 1.0},
    },
    {
        "path": f"{base}/projects/travel.strandcut.json",
        "name": "旅行 vlog",
        "last_opened_unix": now - 3 * 86400,
        "canvas_width": 3840,
        "canvas_height": 2160,
        "duration_secs": 754.0,
        "cover": {"media_path": f"{base}/media/travel.mp4", "source_time_secs": 1.0},
    },
    {
        "path": f"{base}/projects/vertical.strandcut.json",
        "name": "竖屏短片",
        "last_opened_unix": 1749945600,  # 2025-06-15 UTC, fixed date label
        "canvas_width": 1080,
        "canvas_height": 1920,
        "duration_secs": 59.9,
    },
    {
        "path": f"{base}/projects/podcast.strandcut.json",
        "name": "Podcast Ep. 12",
        "last_opened_unix": 1749945600,
        "canvas_width": 1920,
        "canvas_height": 1080,
        "duration_secs": 1830.0,
    },
]
with open(f"{base}/home-fixture.json", "w") as f:
    json.dump({"version": 1, "entries": entries}, f)
PY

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
  local lang="$1" lc="$2" out="$3" launch="$4" scene="$5"
  Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
  local xvfb_pid=$!
  sleep 1
  local -a app_args=() app_env=()
  local delay=4
  if [ "$scene" = "settings" ] || [ "$scene" = "settings-models" ] || [ "$scene" = "settings-automation" ] || [ "$scene" = "settings-version" ] || [ "$scene" = "settings-about" ]; then
    # No argv -> home page, then the QA hook enters the
    # settings page. Fresh config/data per launch so the
    # remembered category and prefs are the defaults.
    rm -rf /tmp/strandcut-visual/config /tmp/strandcut-visual/data
    app_env=(STRANDCUT_OPEN_SETTINGS=1)
    if [ "$scene" = "settings-models" ]; then
      app_env+=(STRANDCUT_SETTINGS_CATEGORY=3)
    fi
    if [ "$scene" = "settings-automation" ]; then
      app_env+=(STRANDCUT_SETTINGS_CATEGORY=6)
    fi
    if [ "$scene" = "settings-version" ]; then
      app_env+=(STRANDCUT_SETTINGS_CATEGORY=7)
    fi
    if [ "$scene" = "settings-about" ]; then
      app_env+=(STRANDCUT_SETTINGS_CATEGORY=8)
    fi
    delay=4
  elif [ "$scene" = "home" ]; then
    # No argv -> home page; fixture injects the fake recent
    # list. Fresh config/data per launch: no leftover crash
    # journal (recovery banner) or thumb cache, so covers
    # extract from the fixture media every run — hence the
    # longer first-grab delay for the async extraction.
    rm -rf /tmp/strandcut-visual/config /tmp/strandcut-visual/data
    app_env=(STRANDCUT_HOME_FIXTURE=/tmp/strandcut-visual/home-fixture.json)
    delay=6
  elif [ "$scene" = "ai-separate" ]; then
    # Editor scene + QA hook opens the separation panel.
    # Fresh data so model state reads not-downloaded.
    rm -rf /tmp/strandcut-visual/config /tmp/strandcut-visual/data
    app_args=(/tmp/strandcut-visual/scene.strandcut.json)
    app_env=(STRANDCUT_OPEN_AI_TOOL=5)
  else
    app_args=(/tmp/strandcut-visual/scene.strandcut.json)
  fi
  env DISPLAY=:99 LC_ALL="$lc" LANG="$lc" STRANDCUT_FONT_FAMILY="DejaVu Sans" \
    XDG_CONFIG_HOME=/tmp/strandcut-visual/config \
    XDG_DATA_HOME=/tmp/strandcut-visual/data \
    "${app_env[@]}" \
    "$APP" "${app_args[@]}" >"/tmp/strandcut-visual/app-$scene-$lang.log" 2>&1 &
  local app_pid=$!
  sleep "$delay"
  local ok=1 grab=1
  while :; do
    if ! kill -0 "$app_pid" 2>/dev/null; then
      echo "$lang: app exited early (launch $launch/$MAX_LAUNCHES):" >&2
      cat "/tmp/strandcut-visual/app-$scene-$lang.log" >&2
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
  local lang="$1" lc="$2" out="$3" scene="$4" launch=1
  while :; do
    if shoot_once "$lang" "$lc" "$out" "$launch" "$scene"; then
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
for spec in "editor zh zh_CN.UTF-8 zh" "editor en en_US.UTF-8 en" \
            "home zh zh_CN.UTF-8 home-zh" "home en en_US.UTF-8 home-en" \
            "settings zh zh_CN.UTF-8 settings-zh" \
            "settings en en_US.UTF-8 settings-en" \
            "settings-models zh zh_CN.UTF-8 settings-models-zh" \
            "settings-models en en_US.UTF-8 settings-models-en" \
            "settings-automation zh zh_CN.UTF-8 settings-automation-zh" \
            "settings-automation en en_US.UTF-8 settings-automation-en" \
            "settings-version zh zh_CN.UTF-8 settings-version-zh" \
            "settings-version en en_US.UTF-8 settings-version-en" \
            "settings-about zh zh_CN.UTF-8 settings-about-zh" \
            "settings-about en en_US.UTF-8 settings-about-en" \
            "ai-separate zh zh_CN.UTF-8 ai-separate-zh" \
            "ai-separate en en_US.UTF-8 ai-separate-en"; do
  set -- $spec
  scene="$1"; lang="$2"; lc="$3"; name="$4"
  shot="/tmp/strandcut-visual/$name.png"
  shoot "$lang" "$lc" "$shot" "$scene"
  if [ "$UPDATE" = "1" ]; then
    cp "$shot" "docs/visual-baseline/$name.png"
    base64 -w76 "$shot" > "docs/visual-baseline/$name.png.b64"
    echo "baseline updated: docs/visual-baseline/$name.png (+ .b64)"
    continue
  fi
  baseline="docs/visual-baseline/$name.png"
  if [ ! -f "$baseline" ] && [ -f "$baseline.b64" ]; then
    # Baseline PNGs are also kept base64-encoded so text-only
    # snapshot pushes still carry them.
    baseline="/tmp/strandcut-visual/$name-baseline.png"
    base64 -d "docs/visual-baseline/$name.png.b64" > "$baseline"
  fi
  if [ ! -f "$baseline" ]; then
    echo "missing baseline docs/visual-baseline/$name.png (run with --update)" >&2
    fail=1
    continue
  fi
  python3 - "$shot" "$baseline" "$name" <<'PY' || fail=1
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

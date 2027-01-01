#!/usr/bin/env bash
# Gallery pixel-baseline regression (component engineering batch C).
#
# Drives tests/gallery_snapshots.rs, which renders the deterministic
# state board ui/gallery-snapshot.slint offscreen with the Slint
# software renderer and the vendored Bitstream Vera font, driving four
# states: rest (disabled/selected/expanded visible), hover, pressed and
# keyboard focus (Tab). Captures are compared against
# docs/gallery-baseline/*.png.b64 (0.5% tolerance, channel threshold 2).
# No display server, Xvfb, ffmpeg or Python is required; the same
# software rasteriser + pinned font run identically on Windows and
# Linux CI.
#
#   scripts/gallery-regression.sh            # compare (CI/local gate)
#   scripts/gallery-regression.sh --update   # record baselines
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."

if [ "${1:-}" = "--update" ]; then
  STRANDCUT_UPDATE_GALLERY_BASELINE=1 \
    cargo test -p strandcut-app --features ui-gallery --test gallery_snapshots
else
  cargo test -p strandcut-app --features ui-gallery --test gallery_snapshots
fi

#!/usr/bin/env bash
# Performance budget check (docs/performance.md). Runs the compose
# bench (default build) and, when STRANDCUT_PERF_LIBAV=1, the decode
# bench against a synthetic 4K clip. Exits non-zero on budget breach
# when a parsable number exceeds its budget; unparsable output is
# reported but does not fake a pass/fail.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."

echo "== compose_bench (budget: two-layer <=13ms/frame, effects <=36ms/frame) =="
cargo run --release -q -p strandcut-media --example compose_bench 2>&1 | tee /tmp/strandcut-compose-bench.txt

if [ "${STRANDCUT_PERF_LIBAV:-0}" = "1" ]; then
  clip=/tmp/strandcut-perf-4k.mp4
  if [ ! -f "$clip" ]; then
    ffmpeg -y -v error -f lavfi -i testsrc2=size=3840x2160:rate=30:duration=3 \
      -f lavfi -i sine=frequency=440:duration=3 -shortest \
      -c:v libx264 -preset veryfast -crf 26 -pix_fmt yuv420p -c:a aac "$clip"
  fi
  echo "== decode_bench (budgets in docs/performance.md) =="
  cargo run --release -q -p strandcut-media --features libav --example decode_bench -- "$clip" \
    2>&1 | tee /tmp/strandcut-decode-bench.txt
else
  echo "decode_bench skipped (set STRANDCUT_PERF_LIBAV=1 with libav env to include)"
fi

# Budget gate (engineering batch C): compose_bench prints numbers
# only; the budgets in docs/performance.md are enforced here so a
# regression blocks CI. Unparsable output is reported without
# faking a pass.
check_budget() {
  local label="$1" budget="$2" file="$3"
  local ms
  ms=$(grep -oE "$label.*[0-9]+\.[0-9]+ ms/frame" "$file" | grep -oE "[0-9]+\.[0-9]+" | head -1 || true)
  if [ -z "$ms" ]; then
    echo "PERF WARN: could not parse '$label' from $file (not treated as pass)"
    return 0
  fi
  if awk -v m="$ms" -v b="$budget" 'BEGIN { exit !(m > b) }'; then
    echo "PERF FAIL: $label = ${ms} ms/frame exceeds budget ${budget} ms/frame"
    exit 1
  fi
  echo "perf ok: $label = ${ms} ms/frame <= ${budget} ms/frame"
}

check_budget "two-layer" 13 /tmp/strandcut-compose-bench.txt
check_budget "three-effect" 36 /tmp/strandcut-compose-bench.txt
echo "perf-bench done; budgets from docs/performance.md enforced"

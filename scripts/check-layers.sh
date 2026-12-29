#!/usr/bin/env bash
# Layered-dependency gate (batch 6, adaptation §4#12):
# workspace crates may only depend downward on the layers
# below. Reads `cargo metadata` (no build) and fails with
# the offending edge named. Golden-frame pixel checks ride
# along in `cargo test` (strandcut-media compose tests).
set -euo pipefail
cd "$(dirname "$0")/.."

cargo metadata --no-deps --format-version 1 | python3 -c '
import json, sys

# Allowed intra-workspace dependencies per crate (layers:
# core < media/ai < export < mcp < app < cli; app embeds
# the mcp HTTP transport for Settings > Automation,
# settings plan batch 3). Anything not listed here is a
# layering violation.
ALLOWED = {
    "strandcut-core": set(),
    "strandcut-media": {"strandcut-core"},
    "strandcut-ai": {"strandcut-core"},
    "strandcut-export": {"strandcut-core", "strandcut-media"},
    "strandcut-app": {
        "strandcut-core", "strandcut-media",
        "strandcut-export", "strandcut-ai", "strandcut-mcp",
    },
    "strandcut-mcp": {
        "strandcut-core", "strandcut-media",
        "strandcut-export", "strandcut-ai",
    },
    "strandcut-cli": {
        "strandcut-core", "strandcut-media",
        "strandcut-export", "strandcut-ai", "strandcut-mcp",
    },
}

meta = json.load(sys.stdin)
workspace = {p["name"] for p in meta["packages"]}
violations = []
for package in meta["packages"]:
    name = package["name"]
    if name not in ALLOWED:
        violations.append(f"{name}: crate not in the layer table (add it deliberately)")
        continue
    for dep in package["dependencies"]:
        dep_name = dep["name"]
        if dep_name in workspace and dep_name not in ALLOWED[name]:
            violations.append(f"{name} -> {dep_name} (forbidden layer edge)")

if violations:
    print("layer check FAILED:")
    for violation in violations:
        print(f"  {violation}")
    sys.exit(1)
print(f"layer check ok ({len(workspace)} crates)")
'

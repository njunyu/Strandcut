#!/usr/bin/env bash
# Generate a CycloneDX-flavoured SBOM (JSON) from Cargo.lock without
# extra tooling: every locked package with version, source and
# checksum. License expressions come from `cargo metadata` when
# available (python3 required). Output: stdout, or $1 if given.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."

out="${1:-/dev/stdout}"
cargo metadata --format-version 1 --locked > /tmp/strandcut-sbom-metadata.json

python3 - "$out" <<'PY'
import json, sys, datetime

with open("/tmp/strandcut-sbom-metadata.json") as f:
    meta = json.load(f)

# Locked set: resolve.nodes package ids; fall back to all packages.
locked = None
if meta.get("resolve"):
    locked = {n["id"] for n in meta["resolve"]["nodes"]}

components = []
for pkg in meta["packages"]:
    if locked is not None and pkg["id"] not in locked:
        continue
    components.append({
        "type": "library",
        "name": pkg["name"],
        "version": pkg["version"],
        "licenses": [{"expression": pkg["license"]}] if pkg.get("license") else [],
        "purl": f"pkg:cargo/{pkg['name']}@{pkg['version']}",
        "properties": [
            {"name": "source", "value": pkg.get("source") or "workspace"},
            {"name": "checksum", "value": pkg.get("checksum") or ""},
        ],
    })
components.sort(key=lambda c: (c["name"], c["version"]))

workspace_version = next(
    (p["version"] for p in meta["packages"] if p["name"] == "strandcut-core"),
    "unknown",
)
sbom = {
    "bomFormat": "CycloneDX",
    "specVersion": "1.5",
    "metadata": {
        "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "component": {
            "type": "application",
            "name": "strandcut",
            "version": workspace_version,
            "licenses": [{"expression": "AGPL-3.0-or-later"}],
        },
        "tools": [{"name": "scripts/sbom.sh (cargo metadata)"}],
    },
    "components": components,
}

with open(sys.argv[1], "w") as f:
    json.dump(sbom, f, indent=2, ensure_ascii=False)
    f.write("\n")
print(f"sbom: {len(components)} components", file=sys.stderr)
PY

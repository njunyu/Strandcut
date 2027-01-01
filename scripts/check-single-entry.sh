#!/bin/sh
# Single-entry gate (docs/single-entry-plan.md batch 4): a pane
# callback invoked via `root.<name>(...)` may be bound in only
# one .slint file under ui/ (same-file repeats are one control
# group). app.slint is the forwarding layer and is exempt.
# Cross-file repeats need a whitelist entry with the reason
# they are not duplicates (different page/object, navigation
# preset). The authoritative check is the Rust test
# crates/strandcut-app/tests/single_entry_guard.rs (runs in
# CI via cargo test); this script is the no-build grep-level
# twin — keep the whitelists in sync.
set -eu
cd "$(dirname "$0")/.."
python3 - <<'PYEOF'
import os
import re
import sys

UI = "crates/strandcut-app/ui"
# Whitelist mirroring crates/strandcut-app/tests/single_entry_guard.rs
# (keep the two in sync; the Rust test is authoritative).
WHITELIST = {
    # settings-page forwards ShortcutRow extracted to settings-cards.slint
    "begin-capture": {"panes/settings-cards.slint", "panes/settings-page.slint"},
    # generic sub-component callback (buttons/rows), not one action
    "clicked": {
        "components/widgets.slint",
        "panes/home-pane.slint",
        "panes/library-pane.slint",
        "panes/mixer-pane.slint",
        "panes/settings-cards.slint",
    },
    # settings-page forwards SettingsModelsPane extracted to settings-models.slint
    "cancel-model-download": {"panes/settings-models.slint", "panes/settings-page.slint"},
    "delete-model": {
        "panes/settings-cards.slint",
        "panes/settings-models.slint",
        "panes/settings-page.slint",
    },
    "download-model": {"panes/settings-models.slint", "panes/settings-page.slint"},
    "select-caption-model": {"panes/settings-models.slint", "panes/settings-page.slint"},
    # settings-page forwards SettingsSystemPane extracted to settings-system.slint
    "set-mcp-enabled": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "apply-mcp-port": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "mcp-token-copied": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "regenerate-mcp-token": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "check-updates": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "open-download-page": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "system-info-copied": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "open-about-link": {"panes/settings-page.slint", "panes/settings-system.slint"},
    "open-about-folder": {"panes/settings-page.slint", "panes/settings-system.slint"},
    # shared RecoveryBanner shown on whichever page is open
    "dismiss-recovery": {"panes/home-pane.slint", "panes/recovery-banner.slint"},
    "recover-autosave": {"panes/home-pane.slint", "panes/recovery-banner.slint"},
    # different pages: home left rail vs editor title bar
    "new-project": {"panes/home-pane.slint", "panes/title-bar.slint"},
    "open-project": {"panes/home-pane.slint", "panes/title-bar.slint"},
    # inspector tabs were removed; speed/keyframes/effects are revealed
    # on demand from library, timeline tray, and clip context menu
    "select-section": {
        "panes/library-pane.slint",
        "panes/timeline-pane.slint",
        "panes/timeline-tray.slint",
    },
    # tray buttons and clip right-click context menu share the same actions
    "add-keyframe-at-playhead": {"panes/timeline-pane.slint", "panes/timeline-tray.slint"},
    "delete-clip": {"panes/timeline-pane.slint", "panes/timeline-tray.slint"},
    "split-clip": {"panes/timeline-pane.slint", "panes/timeline-tray.slint"},
    # AI tools moved to timeline tray; library rows reuse the callback
    "open-ai-tool": {"panes/library-pane.slint", "panes/timeline-tray.slint"},
    # distinct row-level remove actions (recent card vs media asset)
    "remove": {"panes/home-pane.slint", "panes/library-pane.slint"},
}

# Only files reachable from app.slint through relative
# imports can put a button on screen; an unreferenced
# leftover file (snapshot pushes cannot delete) is no entry.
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

bound = {}
for path in sorted(reachable):
    rel = path[len(UI) + 1:].replace("\\", "/")  # Windows path separator
    if rel == "app.slint":
        continue
    for name in set(re.findall(r"root\.([a-z0-9-]+)\s*\(", open(path).read())):
        bound.setdefault(name, set()).add(rel)

fail = 0
for name, files in sorted(bound.items()):
    if len(files) < 2:
        continue
    if WHITELIST.get(name) == files:
        continue
    print(
        f"callback `{name}` bound in multiple panes {sorted(files)}: "
        "one action, one canonical home (docs/command-registry.md "
        "入口归属表); delete the duplicate or whitelist it with a reason",
        file=sys.stderr,
    )
    fail = 1
for name in sorted(WHITELIST):
    if len(bound.get(name, set())) < 2:
        print(f"whitelist entry `{name}` is stale; remove it", file=sys.stderr)
        fail = 1
if not fail:
    print("single-entry ok: every callback bound in one pane (whitelist aside)")
sys.exit(fail)
PYEOF

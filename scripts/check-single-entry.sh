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
import glob
import re
import sys

UI = "crates/strandcut-app/ui"
WHITELIST = {
    # pane-local name, program vs source monitor
    "activate": {"panes/preview-pane.slint", "panes/source-monitor.slint"},
    # generic sub-component callback (buttons/rows)
    "clicked": {
        "components/widgets.slint",
        "panes/color-pane.slint",
        "panes/home-pane.slint",
        "panes/inspector-pane.slint",
        "panes/library-pane.slint",
        "panes/mixer-pane.slint",
        "panes/settings-page.slint",
        "panes/title-bar.slint",
    },
    # shared RecoveryBanner forwarded by the home page
    "dismiss-recovery": {"panes/home-pane.slint", "panes/recovery-banner.slint"},
    "recover-autosave": {"panes/home-pane.slint", "panes/recovery-banner.slint"},
    # different pages: home left rail vs editor title bar
    "new-project": {"panes/home-pane.slint", "panes/title-bar.slint"},
    "open-project": {"panes/home-pane.slint", "panes/title-bar.slint"},
    "open-settings": {"panes/home-pane.slint", "panes/title-bar.slint"},
    # pane-local name, program vs source monitor
    "play-pause": {"panes/preview-pane.slint", "panes/source-monitor.slint"},
    # inspector tabs switch; library add actions preset as navigation
    "select-section": {"panes/inspector-pane.slint", "panes/library-pane.slint"},
}

bound = {}
for path in sorted(glob.glob(UI + "/**/*.slint", recursive=True)):
    rel = path[len(UI) + 1:]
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

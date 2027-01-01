//! Single-entry guard (docs/single-entry-plan.md batch 4,
//! ownership table in docs/command-registry.md).
//!
//! Rule: one GUI action has one canonical home. Mechanically:
//! a pane callback invoked via `root.<name>(...)` may be bound
//! in only one `.slint` file under `ui/` (same-file repeats are
//! one control group: tab rows, model cards, chips). The
//! `app.slint` forwarding layer is exempt (it only re-exports
//! pane callbacks to the window callbacks `main.rs` wires).
//! Cross-file repeats need a whitelist entry below with the
//! reason they are not duplicates (different page, different
//! object, navigation preset); the whitelist must match the
//! tree exactly, so a new duplicate — or a stale entry —
//! fails here. `scripts/check-single-entry.sh` runs the same
//! check without a build; keep the whitelists in sync.
//!
//! Also pinned: every window callback declared in `app.slint`
//! has an `on_<name>` handler in `main.rs` (the feature-audit
//! "callback 全接线" conclusion, docs/feature-audit.md), and
//! every registry command id appears in the ownership table.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `.slint` files reachable from `app.slint` through relative
/// imports. Only reachable files can put a button on screen;
/// an unreferenced leftover file (snapshot pushes cannot
/// delete files, so the remote may carry one) is not an entry.
fn reachable_slint_files(ui_dir: &Path) -> Vec<PathBuf> {
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for part in path.components() {
            match part {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other.as_os_str()),
            }
        }
        out
    }
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut stack = vec![ui_dir.join("app.slint")];
    while let Some(file) = stack.pop() {
        let file = normalize(&file);
        if !seen.insert(file.clone()) {
            continue;
        }
        let source = std::fs::read_to_string(&file).expect("read reachable slint file");
        for line in source.lines() {
            let line = line.trim();
            if !line.starts_with("import") {
                continue;
            }
            if let Some(start) = line.find('"') {
                if let Some(end) = line[start + 1..].find('"') {
                    let import = &line[start + 1..start + 1 + end];
                    if import.ends_with(".slint") && import != "std-widgets.slint" {
                        stack.push(file.parent().expect("slint parent dir").join(import));
                    }
                }
            }
        }
    }
    seen.into_iter().collect()
}

/// Callback names invoked as `root.<name>(` in one file.
fn invoked_root_callbacks(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut rest = source;
    while let Some(pos) = rest.find("root.") {
        rest = &rest[pos + "root.".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect();
        if !name.is_empty() && rest[name.len()..].starts_with('(') {
            names.insert(name);
        }
    }
    names
}

/// Whitelisted cross-file bindings: callback -> (files, reason).
/// Files are relative to `ui/`.
fn whitelist() -> BTreeMap<&'static str, (BTreeSet<&'static str>, &'static str)> {
    let entry = |files: &[&'static str], reason: &'static str| {
        (files.iter().copied().collect::<BTreeSet<_>>(), reason)
    };
    BTreeMap::from([
        (
            "begin-capture",
            entry(
                &["panes/settings-cards.slint", "panes/settings-page.slint"],
                "settings-page forwards ShortcutRow extracted to settings-cards.slint",
            ),
        ),
        (
            "clicked",
            entry(
                &[
                    "components/widgets.slint",
                    "panes/home-pane.slint",
                    "panes/library-pane.slint",
                    "panes/mixer-pane.slint",
                    "panes/settings-cards.slint",
                ],
                "generic sub-component callback (buttons/rows), not one action",
            ),
        ),
        (
            "cancel-model-download",
            entry(
                &["panes/settings-models.slint", "panes/settings-page.slint"],
                "settings-page forwards SettingsModelsPane extracted to settings-models.slint",
            ),
        ),
        (
            "delete-model",
            entry(
                &[
                    "panes/settings-cards.slint",
                    "panes/settings-models.slint",
                    "panes/settings-page.slint",
                ],
                "settings-page forwards SettingsModelsPane and ModelCard",
            ),
        ),
        (
            "download-model",
            entry(
                &["panes/settings-models.slint", "panes/settings-page.slint"],
                "settings-page forwards SettingsModelsPane extracted to settings-models.slint",
            ),
        ),
        (
            "select-caption-model",
            entry(
                &["panes/settings-models.slint", "panes/settings-page.slint"],
                "settings-page forwards SettingsModelsPane extracted to settings-models.slint",
            ),
        ),
        (
            "set-mcp-enabled",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "apply-mcp-port",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "mcp-token-copied",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "regenerate-mcp-token",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "check-updates",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "open-download-page",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "system-info-copied",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "open-about-link",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "open-about-folder",
            entry(
                &["panes/settings-page.slint", "panes/settings-system.slint"],
                "settings-page forwards SettingsSystemPane extracted to settings-system.slint",
            ),
        ),
        (
            "dismiss-recovery",
            entry(
                &["panes/home-pane.slint", "panes/recovery-banner.slint"],
                "home page forwards the shared RecoveryBanner component; \
                 the editor instance is forwarded in app.slint — one banner, \
                 shown on whichever page is open",
            ),
        ),
        (
            "new-project",
            entry(
                &["panes/home-pane.slint", "panes/title-bar.slint"],
                "different pages: home left rail vs editor title bar",
            ),
        ),
        (
            "open-project",
            entry(
                &["panes/home-pane.slint", "panes/title-bar.slint"],
                "different pages: home left rail vs editor title bar",
            ),
        ),
        (
            "recover-autosave",
            entry(
                &["panes/home-pane.slint", "panes/recovery-banner.slint"],
                "same shared RecoveryBanner as dismiss-recovery",
            ),
        ),
        (
            "select-section",
            entry(
                &[
                    "panes/library-pane.slint",
                    "panes/timeline-pane.slint",
                    "panes/timeline-tray.slint",
                ],
                "inspector tabs were removed; speed/keyframes/effects are \
                 revealed on demand from library, timeline tray, and clip context menu",
            ),
        ),
        (
            "add-keyframe-at-playhead",
            entry(
                &["panes/timeline-pane.slint", "panes/timeline-tray.slint"],
                "tray button and clip right-click context menu share the same action",
            ),
        ),
        (
            "delete-clip",
            entry(
                &["panes/timeline-pane.slint", "panes/timeline-tray.slint"],
                "tray delete button and clip right-click context menu share unified delete",
            ),
        ),
        (
            "split-clip",
            entry(
                &["panes/timeline-pane.slint", "panes/timeline-tray.slint"],
                "tray split button and clip right-click context menu share the same action",
            ),
        ),
        (
            "open-ai-tool",
            entry(
                &["panes/library-pane.slint", "panes/timeline-tray.slint"],
                "AI tools moved to timeline tray; library rows reuse the callback for visual AI entries",
            ),
        ),
        (
            "remove",
            entry(
                &["panes/home-pane.slint", "panes/library-pane.slint"],
                "distinct row-level remove actions (recent project card vs media library asset)",
            ),
        ),
    ])
}

#[test]
fn each_callback_is_bound_in_one_pane() {
    let ui_dir = manifest_dir().join("ui");
    let files = reachable_slint_files(&ui_dir);
    assert!(
        files.len() > 10,
        "expected the full pane set reachable from app.slint, found {}",
        files.len()
    );

    let mut bound_in: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in &files {
        let rel = file
            .strip_prefix(&ui_dir)
            .expect("ui file under ui dir")
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "app.slint" {
            continue; // forwarding layer, exempt by design
        }
        let source = std::fs::read_to_string(file).expect("read slint file");
        for name in invoked_root_callbacks(&source) {
            bound_in.entry(name).or_default().insert(rel.clone());
        }
    }

    let whitelist = whitelist();
    let mut problems = Vec::new();
    for (name, files) in &bound_in {
        if files.len() < 2 {
            continue;
        }
        match whitelist.get(name.as_str()) {
            Some((allowed, _))
                if allowed
                    .iter()
                    .map(|f| f.to_string())
                    .collect::<BTreeSet<_>>()
                    == *files => {}
            Some((allowed, reason)) => problems.push(format!(
                "callback `{name}` bound in {files:?}, whitelist allows {allowed:?} ({reason}); \
                 update the entry only if the new binding is not a duplicate entry"
            )),
            None => problems.push(format!(
                "callback `{name}` bound in multiple panes {files:?}: one action, one \
                 canonical home (docs/command-registry.md 入口归属表); delete the duplicate \
                 entry or whitelist it here with the reason it is not a duplicate"
            )),
        }
    }
    for name in whitelist.keys() {
        match bound_in.get(*name) {
            Some(files) if files.len() >= 2 => {}
            _ => problems.push(format!(
                "whitelist entry `{name}` is stale (no longer bound in multiple panes); \
                 remove it"
            )),
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_window_callback_is_wired_in_main() {
    let app = std::fs::read_to_string(manifest_dir().join("ui/app.slint")).expect("read app.slint");
    // Callback handlers live across the bin sources (main.rs + the
    // domain modules split out in engineering batch A, incl. wiring/).
    let src_dir = manifest_dir().join("src");
    let mut main = std::fs::read_to_string(src_dir.join("main.rs")).expect("read main.rs");
    for entry in std::fs::read_dir(&src_dir).expect("read src") {
        let path = entry.expect("src entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            main.push_str(&std::fs::read_to_string(&path).expect("read bin source"));
        }
    }
    let wiring_dir = src_dir.join("wiring");
    for entry in std::fs::read_dir(&wiring_dir).expect("read wiring") {
        let path = entry.expect("wiring entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            main.push_str(&std::fs::read_to_string(&path).expect("read wiring source"));
        }
    }
    let mut declared = Vec::new();
    for line in app.lines() {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix("callback ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
                .collect();
            if !name.is_empty() {
                declared.push(name);
            }
        }
    }
    assert!(
        declared.len() > 100,
        "expected the full window callback set, found {}",
        declared.len()
    );
    let unwired: Vec<&String> = declared
        .iter()
        .filter(|name| !main.contains(&format!("on_{}", name.replace('-', "_"))))
        .collect();
    assert!(
        unwired.is_empty(),
        "app.slint callbacks with no on_ handler in main.rs (dead buttons): {unwired:?}"
    );
}

#[test]
fn ownership_table_covers_every_registry_command() {
    let doc = std::fs::read_to_string(manifest_dir().join("../../docs/command-registry.md"))
        .expect("read docs/command-registry.md");
    let missing: Vec<&str> = strandcut_core::registry::COMMANDS
        .iter()
        .map(|meta| meta.id)
        .filter(|id| !doc.contains(&format!("`{id}`")))
        .collect();
    assert!(
        missing.is_empty(),
        "registry commands missing from the 入口归属表 in docs/command-registry.md: {missing:?}"
    );
}

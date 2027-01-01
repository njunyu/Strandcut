//! Component-engineering guard (docs/component-engineering.md).
//!
//! The big-factory component rules, enforced mechanically so
//! they cannot drift silently:
//!
//! 1. Naming: component names PascalCase, `.slint` file names
//!    kebab-case.
//! 2. File size: panes/components stay under the ~600-line
//!    target (docs/ui-components.md); the whitelist pins the
//!    current over-target files at a ceiling so they can only
//!    shrink, and a stale entry fails.
//! 3. Accessibility: every sub-component (non-exported, plus
//!    the exported base components) that takes pointer input
//!    via TouchArea declares accessible-role + accessible-label.
//!    Exported panes are exempt: their TouchAreas are scrims
//!    and drag surfaces, and their rows/controls carry the
//!    semantics (checked by the same rule where they are
//!    sub-components; list rows inline in panes are covered
//!    by review + the state matrix in the report).
//! 4. Tokens: no color literals outside theme.slint (same rule
//!    as scripts/check-ui-tokens.sh, repeated here so `cargo
//!    test` alone catches it), and no hardcoded font-size /
//!    border-radius that duplicates a Theme token value —
//!    remaining literals are display/geometry values with no
//!    token, whitelisted by (file, declaration) with reasons.
//! 5. State matrix: interactive base components implement
//!    hover + pressed + keyboard focus + accessible semantics
//!    in source; std-widget wrappers (SliderRow/Dropdown)
//!    delegate states to the std widget and are exempt with
//!    the reason recorded.
//! 6. Docs catalogue: every exported base component has a heading in
//!    docs/components.md (generated from ui/components/manifest.json
//!    and verified by tests/ui_contract.rs).
//! 7. Virtualization: the library asset list stays a ListView
//!    (component plan batch 2); regressing to ScrollView+for
//!    over `assets` fails here.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn ui_dir() -> PathBuf {
    manifest_dir().join("ui")
}

/// `.slint` files reachable from `app.slint` through
/// relative imports (relative path, source). Only
/// reachable files render; an unreferenced leftover file
/// (snapshot pushes cannot delete files, so the remote may
/// carry one — CI #78 failed exactly this way on the
/// deleted settings-panel.slint) is not part of the UI.
/// Same rule as single_entry_guard.rs.
fn slint_files() -> Vec<(String, String)> {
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
    let base = ui_dir();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    // Additional UI roots outside app.slint: the dev-only component
    // states gallery (feature `ui-gallery`), its deterministic
    // snapshot board, and the behaviour-test harness. They follow the
    // same naming/token rules.
    let mut stack = vec![base.join("app.slint")];
    for extra in [
        "gallery.slint",
        "gallery-snapshot.slint",
        "test-harness.slint",
    ] {
        let path = base.join(extra);
        if path.exists() {
            stack.push(path);
        }
    }
    let mut out = Vec::new();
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
        let rel = file
            .strip_prefix(&base)
            .expect("under ui")
            .to_string_lossy()
            .replace('\\', "/");
        out.push((rel, source));
    }
    out.sort();
    out
}

struct ComponentBlock {
    file: String,
    name: String,
    exported: bool,
    body: String,
}

/// Component definitions with their brace-balanced bodies.
fn component_blocks(files: &[(String, String)]) -> Vec<ComponentBlock> {
    let mut blocks = Vec::new();
    for (file, source) in files {
        let mut rest = source.as_str();
        // Definitions only: `component X` / `export component X`
        // at line start (comments mentioning components are not
        // definitions).
        let find_def = |text: &str| -> Option<(usize, bool)> {
            let mut offset = 0;
            for line in text.split_inclusive('\n') {
                let trimmed = line.trim_start();
                let indent = line.len() - trimmed.len();
                if let Some(rest) = trimmed.strip_prefix("export component ") {
                    let _ = rest;
                    return Some((offset + indent + "export ".len(), true));
                }
                if trimmed.starts_with("component ") {
                    return Some((offset + indent, false));
                }
                offset += line.len();
            }
            None
        };
        while let Some((pos, exported)) = find_def(rest) {
            let after = &rest[pos + "component ".len()..];
            let name: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if name.is_empty() {
                rest = after;
                continue;
            }
            let Some(open) = after.find('{') else { break };
            let mut depth = 0i32;
            let mut end = after.len();
            for (i, c) in after[open..].char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = open + i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            blocks.push(ComponentBlock {
                file: file.clone(),
                name,
                exported,
                body: after[open..end].to_string(),
            });
            rest = &after[end..];
        }
    }
    blocks
}

#[test]
fn naming_conventions_hold() {
    let files = slint_files();
    assert!(files.len() > 20, "expected the full ui tree");
    let mut problems = Vec::new();
    for (file, _) in &files {
        let stem = file.rsplit('/').next().unwrap_or(file);
        let stem = stem.strip_suffix(".slint").unwrap_or(stem);
        let kebab = !stem.is_empty()
            && stem
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !kebab {
            problems.push(format!("{file}: file name is not kebab-case"));
        }
    }
    for block in component_blocks(&files) {
        let pascal = block
            .name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
            && block.name.chars().all(|c| c.is_ascii_alphanumeric());
        if !pascal {
            problems.push(format!(
                "{}: component `{}` is not PascalCase",
                block.file, block.name
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn pane_files_stay_under_size_target() {
    // ~600-line target (docs/ui-components.md). app.slint is
    // the Rust API surface, exempt by construction. Whitelist
    // ceilings are ratchets: over-target files may only shrink.
    const TARGET: usize = 620;
    let ceilings: &[(&str, usize, &str)] = &[];
    let files = slint_files();
    let mut problems = Vec::new();
    let mut used = BTreeSet::new();
    for (file, source) in &files {
        if file == "app.slint" || file == "theme.slint" || file == "types.slint" {
            continue;
        }
        let lines = source.lines().count();
        if lines <= TARGET {
            continue;
        }
        match ceilings.iter().find(|(f, _, _)| f == file) {
            Some((_, ceiling, _)) if lines <= *ceiling => {
                used.insert(file.clone());
            }
            Some((_, ceiling, reason)) => problems.push(format!(
                "{file}: {lines} lines exceeds its ratchet ceiling {ceiling} ({reason}); \
                 split it instead of raising the ceiling"
            )),
            None => problems.push(format!(
                "{file}: {lines} lines exceeds the {TARGET}-line component target; \
                 split it or whitelist it here with a ceiling and reason"
            )),
        }
    }
    for (file, _, _) in ceilings {
        if !used.contains(*file) {
            problems.push(format!(
                "size whitelist entry `{file}` is stale (now under target); remove it"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn touch_subcomponents_declare_accessible_semantics() {
    let files = slint_files();
    let mut problems = Vec::new();
    for block in component_blocks(&files) {
        let is_base = block.file.starts_with("components/");
        if block.exported && !is_base {
            continue; // pane scrims/drag surfaces; see module doc
        }
        if !block.body.contains("TouchArea") {
            continue;
        }
        for required in ["accessible-role", "accessible-label"] {
            if !block.body.contains(required) {
                problems.push(format!(
                    "{}: component `{}` takes pointer input but declares no {required}",
                    block.file, block.name
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn theme_tokens_are_the_only_visual_values() {
    // Display/geometry literals with no token (file, declaration).
    let literal_whitelist: &[(&str, &str, &str)] = &[
        (
            "panes/timeline-pane.slint",
            "font-size: 10px;",
            "ruler tick micro-labels",
        ),
        (
            "panes/preview-pane.slint",
            "font-size: 16px;",
            "program timecode",
        ),
        (
            "panes/home-pane.slint",
            "font-size: 22px;",
            "home greeting display size",
        ),
        (
            "panes/home-pane.slint",
            "font-size: 24px;",
            "home hero display size",
        ),
        (
            "panes/library-pane.slint",
            "border-radius: 5px;",
            "asset/browser row card radius",
        ),
        (
            "panes/settings-cards.slint",
            "border-radius: 10px;",
            "model card radius",
        ),
        (
            "panes/settings-cards.slint",
            "border-radius: 2px;",
            "speed-tier micro geometry",
        ),
        (
            "panes/timeline-pane.slint",
            "border-radius: 2px;",
            "clip/keyframe micro geometry",
        ),
        (
            "panes/timeline-pane.slint",
            "border-radius: 3px;",
            "clip micro geometry",
        ),
    ];
    let named_colors = [
        "white", "black", "red", "green", "blue", "gray", "grey", "yellow", "orange", "purple",
        "pink", "brown", "cyan", "magenta",
    ];
    let mut problems = Vec::new();
    let mut used = BTreeSet::new();
    for (file, source) in slint_files() {
        if file == "theme.slint" {
            continue;
        }
        for line in source.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            // Hex color literal (token script rule).
            let bytes = trimmed.as_bytes();
            for (i, b) in bytes.iter().enumerate() {
                if *b == b'#'
                    && bytes[i + 1..]
                        .iter()
                        .take_while(|c| c.is_ascii_hexdigit())
                        .count()
                        >= 3
                {
                    problems.push(format!(
                        "{file}: color literal outside theme.slint: {trimmed}"
                    ));
                }
            }
            for color in named_colors {
                if trimmed.contains(&format!(": {color};")) {
                    problems.push(format!(
                        "{file}: named color outside theme.slint: {trimmed}"
                    ));
                }
            }
            // Hardcoded font-size / border-radius in px.
            for prop in ["font-size: ", "border-radius: "] {
                if let Some(pos) = trimmed.find(prop) {
                    let rest = &trimmed[pos + prop.len()..];
                    let value: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if !value.is_empty() && rest[value.len()..].starts_with("px;") {
                        let decl = format!("{prop}{value}px;");
                        match literal_whitelist
                            .iter()
                            .find(|(f, d, _)| *f == file && *d == decl)
                        {
                            Some(_) => {
                                used.insert((file.clone(), decl));
                            }
                            None => problems.push(format!(
                                "{file}: hardcoded `{decl}` — use the Theme token \
                                 (docs/ui-components.md) or whitelist it here with a reason"
                            )),
                        }
                    }
                }
            }
        }
    }
    for (file, decl, _) in literal_whitelist {
        if !used.contains(&(file.to_string(), decl.to_string())) {
            problems.push(format!(
                "literal whitelist entry `{file}` `{decl}` is stale; remove it"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn base_components_implement_the_state_matrix() {
    // Interactive base components and the states each must
    // implement in source. SliderRow/Dropdown delegate to std
    // widgets (their states are upstream's); Panel/Separator
    // are non-interactive surfaces.
    let required: &[(&str, &[&str])] = &[
        (
            "IconButton",
            &[
                "has-hover",
                "pressed",
                "has-focus",
                "accessible-role",
                "accessible-checked",
                "accessible-enabled",
                "accessible-action-default",
            ],
        ),
        (
            "TabButton",
            &[
                "has-hover",
                "pressed",
                "has-focus",
                "accessible-role",
                "accessible-item-selected",
                "accessible-enabled",
                "accessible-action-default",
            ],
        ),
        (
            "Splitter",
            &[
                "has-hover",
                "pressed",
                "accessible-role",
                "accessible-value",
                "accessible-action-increment",
                "accessible-action-decrement",
            ],
        ),
        ("SliderRow", &["accessible-label"]),
    ];
    let files = slint_files();
    let blocks = component_blocks(&files);
    let mut problems = Vec::new();
    for (name, states) in required {
        match blocks.iter().find(|b| b.name == *name) {
            Some(block) => {
                for state in *states {
                    if !block.body.contains(state) {
                        problems.push(format!(
                            "base component `{name}` is missing state/semantics `{state}` \
                             (state matrix in docs/component-engineering.md)"
                        ));
                    }
                }
            }
            None => problems.push(format!("base component `{name}` not found")),
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn base_components_are_catalogued_in_docs() {
    // docs/components.md is generated from ui/components/manifest.json
    // and verified byte-for-byte by tests/ui_contract.rs; this test
    // catches the doc going missing or losing an entry.
    let doc = std::fs::read_to_string(manifest_dir().join("../../docs/components.md"))
        .expect("read docs/components.md");
    let files = slint_files();
    let missing: Vec<String> = component_blocks(&files)
        .into_iter()
        .filter(|b| b.exported && b.file.starts_with("components/"))
        .map(|b| b.name)
        .filter(|name| !doc.contains(&format!("## {name}\n")))
        .collect();
    assert!(
        missing.is_empty(),
        "exported base components missing from the catalogue in \
         docs/components.md: {missing:?}"
    );
}

#[test]
fn library_asset_list_stays_virtualized() {
    let source = std::fs::read_to_string(ui_dir().join("panes/library-pane.slint"))
        .expect("read library pane");
    assert!(
        source.contains("ListView"),
        "library asset rows must stay in a virtualized ListView \
         (component plan batch 2, docs/component-engineering.md)"
    );
    assert!(
        source.contains("audio-assets"),
        "audio category must bind the Rust-filtered audio-assets model \
         (ListView cannot zero-height hide rows)"
    );
}

//! Workspace-wide source-size ratchet (engineering batch A):
//! no `src/**/*.rs` file may exceed `MAX_LINES`. Growing a file
//! past the cap requires either splitting it or adding an explicit
//! `EXEMPT` entry with a reason (data tables and the typed-command
//! core are the only accepted exceptions today).
//!
//! This runs in strandcut-core so it executes for every workspace
//! test run without adding a new crate.

use std::fs;
use std::path::{Path, PathBuf};

const MAX_LINES: usize = 1500;
/// Test files get a higher cap (test code is naturally longer and
/// only grows with coverage), but still ratcheted.
const MAX_TEST_LINES: usize = 2000;

fn is_test_file(rel: &str) -> bool {
    rel.contains("/tests/") || rel.ends_with("_tests.rs")
}

/// (file, reason) — exemptions must carry a justification and are
/// reviewed on every edit to the file.
const EXEMPT: &[(&str, &str)] = &[
    // Typed-command core: enum + validation + apply + inverse for
    // the whole command set is one cohesive unit; splitting the
    // match arms across files was judged higher-risk than the size.
    ("crates/strandcut-core/src/command.rs", "typed-command core"),
    // Command registry: a declarative table (id/label/shortcut/
    // enablement per command), not logic.
    ("crates/strandcut-core/src/registry.rs", "command table"),
    // Bundled zh/en translation table (flat Key -> string data).
    ("crates/strandcut-app/src/i18n.rs", "translation table"),
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate has parent")
        .parent()
        .expect("crates has parent")
        .to_path_buf()
}

#[test]
fn source_files_stay_under_the_line_cap() {
    let root = workspace_root();
    let mut offenders = Vec::new();
    let crates_dir = root.join("crates");
    let mut stack = vec![crates_dir.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                let name = path.file_name().unwrap().to_string_lossy();
                if name == "target" || name.starts_with('.') {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let count = std::fs::read_to_string(&path)
                    .expect("read source")
                    .lines()
                    .count();
                let rel = path
                    .strip_prefix(&root)
                    .expect("under workspace")
                    .to_string_lossy()
                    .replace('\\', "/");
                let cap = if is_test_file(&rel) {
                    MAX_TEST_LINES
                } else {
                    MAX_LINES
                };
                if count <= cap {
                    continue;
                }
                if !is_test_file(&rel) && EXEMPT.iter().any(|(f, _)| *f == rel) {
                    continue;
                }
                offenders.push(format!("{rel}: {count} lines (cap {cap})"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "files over the {MAX_LINES}-line cap (split them or add an \
         EXEMPT entry with a reason): {offenders:?}"
    );
}

#[test]
fn exemptions_still_exist_and_still_exceed_the_cap() {
    // Keep the allowlist honest: a listed file must exist and still
    // be over the cap (otherwise the exemption is stale).
    let root = workspace_root();
    let stale: Vec<String> = EXEMPT
        .iter()
        .filter_map(|(file, _)| {
            let count = std::fs::read_to_string(root.join(file))
                .unwrap_or_else(|e| panic!("read {file}: {e}"))
                .lines()
                .count();
            (count <= MAX_LINES).then(|| format!("{file}: {count}"))
        })
        .collect();
    assert!(
        stale.is_empty(),
        "stale EXEMPT entries (file now under the cap, remove it): {stale:?}"
    );
}

/// Dependency ratchet (engineering batch D): the number of resolved
/// packages in Cargo.lock may not grow. Adding a dependency requires
/// an explicit baseline bump (and a NOTICE/Cargo.toml justification).
const DEP_BASELINE: usize = 617;

#[test]
fn dependency_count_stays_at_the_baseline() {
    let root = workspace_root();
    let lock = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    let count = lock.lines().filter(|l| l.trim() == "[[package]]").count();
    let bump = std::env::var_os("STRANDCUT_UPDATE_DEP_BASELINE").is_some();
    if bump {
        fs::write(
            root.join("crates/strandcut-core/tests/workspace_guards.rs"),
            fs::read_to_string(root.join("crates/strandcut-core/tests/workspace_guards.rs"))
                .expect("read guard")
                .replace(
                    &format!("const DEP_BASELINE: usize = {DEP_BASELINE};"),
                    &format!("const DEP_BASELINE: usize = {count};"),
                ),
        )
        .expect("write guard");
        println!("DEP_BASELINE bumped to {count}");
        return;
    }
    assert!(
        count <= DEP_BASELINE,
        "dependency count grew: {count} > baseline {DEP_BASELINE}. \
         New dependencies need a review + intentional baseline bump \
         (STRANDCUT_UPDATE_DEP_BASELINE=1) and a NOTICE/Cargo.toml \
         justification"
    );
}

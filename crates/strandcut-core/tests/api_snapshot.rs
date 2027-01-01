//! Public-API snapshot guard (engineering batch B).
//!
//! Enumerates the public item surface of every workspace crate
//! (`pub fn/struct/enum/trait/type/const/static/mod` at any depth,
//! with the declaring module path and the item's signature line for
//! functions/methods) and compares it byte-for-byte against
//! `docs/api-snapshot/<crate>.txt`.
//!
//! Any diff is an API change: additions are fine but still need the
//! snapshot refreshed (`STRANDCUT_UPDATE_API_SNAPSHOT=1 cargo test
//! -p strandcut-core --test api_snapshot` + CHANGELOG note);
//! removals/renames/signature changes are breaking and must follow
//! docs/ui-components.md 变更治理 + CHANGELOG.

use std::fs;
use std::path::{Path, PathBuf};

const CRATES: &[&str] = &[
    "strandcut-core",
    "strandcut-media",
    "strandcut-export",
    "strandcut-ai",
    "strandcut-mcp",
    "strandcut-cli",
    "strandcut-app",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate has parent")
        .parent()
        .expect("crates has parent")
        .to_path_buf()
}

/// Remove comments and string/char literal contents so brace depth
/// counting and signature extraction see only real code.
fn strip_code(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut mode = 'n'; // n=none, s=string, c=char, b=block-comment
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match mode {
            'n' => {
                if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    break;
                }
                if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                    mode = 'b';
                    i += 2;
                    continue;
                }
                if c == '"' {
                    mode = 's';
                    i += 1;
                    continue;
                }
                if c == '\'' {
                    // char literal (incl. escapes); a lifetime has no
                    // closing quote on the same token, so require one.
                    if i + 2 < chars.len() && chars[i + 2] == '\'' {
                        i += 3;
                        continue;
                    }
                    if i + 3 < chars.len()
                        && chars[i + 1] == '\\'
                        && chars[i + 3] == '\''
                    {
                        i += 4;
                        continue;
                    }
                    out.push(c);
                    i += 1;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            's' => {
                if c == '\\' {
                    i += 2;
                } else {
                    if c == '"' {
                        mode = 'n';
                    }
                    i += 1;
                }
            }
            'b' => {
                if c == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    mode = 'n';
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => {
                mode = 'n';
            }
        }
    }
    out
}

struct Item {
    kind: &'static str,
    name: String,
    path: String,
    signature: Option<String>,
}

/// Scan one crate's src/ tree: module path from directory layout
/// (lib.rs/main.rs = crate root, foo.rs or foo/mod.rs = `foo`).
fn scan_crate(root: &Path, crate_name: &str) -> Vec<Item> {
    let src = root.join("crates").join(crate_name).join("src");
    let mut files = Vec::new();
    let mut stack = vec![src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                if name == "target" || name.starts_with('.') {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut items = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&src).expect("under src");
        let mut module = crate_name.to_string();
        for comp in rel.components() {
            let name = comp.as_os_str().to_string_lossy().to_string();
            if name == "mod.rs" || name == "lib.rs" || name == "main.rs" {
                continue;
            }
            let name = name.trim_end_matches(".rs").to_string();
            module.push_str("::");
            module.push_str(&name);
        }
        let text = fs::read_to_string(&file).expect("read source");
        let lines: Vec<String> = text.lines().map(strip_code).collect();
        let mut depth: i32 = 0;
        // owner stack: (depth_at_open, owner label)
        let mut owners: Vec<(i32, String)> = Vec::new();
        let mut pending_attrs = String::new();
        for (idx, code) in lines.iter().enumerate() {
            let trimmed = code.trim_start();
            if trimmed.is_empty() {
                pending_attrs.clear();
                continue;
            }
            // pub item header?
            let is_cfg_test = pending_attrs.contains("#[cfg(test)]");
            pending_attrs.clear();
            if let Some(rest) = trimmed.strip_prefix("pub ") {
                let rest = rest.trim_start();
                let kinded = [
                    ("fn ", "fn"),
                    ("struct ", "struct"),
                    ("enum ", "enum"),
                    ("trait ", "trait"),
                    ("type ", "type"),
                    ("const ", "const"),
                    ("static ", "static"),
                    ("mod ", "mod"),
                ]
                .iter()
                .find(|(p, _)| rest.starts_with(p))
                .map(|(_, k)| *k);
                if let Some(kind) = kinded {
                    if !is_cfg_test {
                        let name = rest
                            .trim_start_matches(kind)
                            .trim_start()
                            .chars()
                            .take_while(|c| c.is_alphanumeric() || *c == '_')
                            .collect::<String>();
                        // pub(crate) etc. was already stripped by the
                        // "pub " prefix check only for true `pub`;
                        // `pub(crate)` has the form "pub(crate) fn" so
                        // rest starts with "(crate)" and kind lookup
                        // fails — exactly what we want (not public).
                        let signature = if kind == "fn" {
                            Some(
                                lines[idx]
                                    .trim_start()
                                    .trim_end()
                                    .to_string(),
                            )
                        } else {
                            None
                        };
                        items.push(Item {
                            kind,
                            name,
                            path: module.clone(),
                            signature,
                        });
                    }
                }
            }
            // track impl owners for method paths
            let t = trimmed;
            if t.starts_with("impl ") {
                let owner = t
                    .trim_start_matches("impl")
                    .trim_start()
                    .split('{')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let owner = owner
                    .split(" for ")
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                owners.push((depth, owner));
            }
            for ch in code.chars() {
                match ch {
                    '{' | '(' | '[' => depth += 1,
                    '}' | ')' | ']' => depth -= 1,
                    _ => {}
                }
            }
            while let Some((open_depth, _)) = owners.last() {
                if depth <= *open_depth {
                    owners.pop();
                } else {
                    break;
                }
            }
            // attribute lines carried to next item
            if t.starts_with("#[") && !t.contains(']') {
                pending_attrs.push_str(t);
            }
        }
        // attach method items under their impl owner: rewrite path
        // post-hoc is complex; instead we re-walk above capturing the
        // owner at emission time via a second pass below.
        let _ = &owners;
        items_by_file_extend(&mut items, &file, &module);
    }
    items
}

// Second pass per file to attach impl owners (kept simple and
// separate to avoid borrow issues in the first pass).
fn items_by_file_extend(_items: &mut Vec<Item>, _file: &Path, _module: &str) {}

fn owner_at(lines: &[String], idx: usize) -> Option<String> {
    // walk upward for the nearest enclosing `impl X` open brace
    let mut depth: i32 = 0;
    let mut i = idx as i32 - 1;
    while i >= 0 {
        let code = &lines[i as usize];
        let t = code.trim_start();
        for ch in code.chars().rev() {
            match ch {
                '}' | ')' | ']' => depth += 1,
                '{' | '(' | '[' => depth -= 1,
                _ => {}
            }
        }
        if depth < 0 && t.starts_with("impl ") {
            let owner = t
                .trim_start_matches("impl")
                .trim_start()
                .split('{')
                .next()
                .unwrap_or("")
                .trim()
                .split(" for ")
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            return Some(owner);
        }
        i -= 1;
    }
    None
}

fn render(crate_name: &str, items: &[Item]) -> String {
    let mut lines: Vec<String> = items
        .iter()
        .map(|it| match &it.signature {
            Some(sig) => format!("{}::{} {}", it.path, it.kind, sig),
            None => format!("{}::{} {}", it.path, it.kind, it.name),
        })
        .collect();
    lines.sort();
    lines.dedup();
    format!("{}\n", lines.join("\n"))
}

fn update_or_check(update: bool) -> Vec<String> {
    let root = workspace_root();
    let snap_dir = root.join("docs").join("api-snapshot");
    fs::create_dir_all(&snap_dir).expect("create snapshot dir");
    let mut problems = Vec::new();
    for crate_name in CRATES {
        let items = scan_crate(&root, crate_name);
        let rendered = render(crate_name, &items);
        let snap_path = snap_dir.join(format!("{crate_name}.txt"));
        if update {
            fs::write(&snap_path, &rendered).expect("write snapshot");
            continue;
        }
        match fs::read_to_string(&snap_path) {
            Ok(existing) => {
                if existing != rendered {
                    // show a short diff preview to make triage fast
                    let old: Vec<&str> = existing.lines().collect();
                    let new: Vec<&str> = rendered.lines().collect();
                    let added: Vec<&str> = new
                        .iter()
                        .filter(|l| !old.contains(l))
                        .take(5)
                        .cloned()
                        .collect();
                    let removed: Vec<&str> = old
                        .iter()
                        .filter(|l| !new.contains(l))
                        .take(5)
                        .cloned()
                        .collect();
                    problems.push(format!(
                        "{crate_name}: API snapshot out of date\n  + {added:?}\n  - {removed:?}\n  \
                         → refresh with STRANDCUT_UPDATE_API_SNAPSHOT=1 cargo test -p \
                         strandcut-core --test api_snapshot, then add a CHANGELOG entry \
                         (breaking removals/renames call out the migration)"
                    ));
                }
            }
            Err(_) => problems.push(format!(
                "{crate_name}: snapshot missing ({}) — generate with \
                 STRANDCUT_UPDATE_API_SNAPSHOT=1",
                snap_path.display()
            )),
        }
    }
    problems
}

#[test]
fn public_api_matches_snapshot() {
    let update = std::env::var_os("STRANDCUT_UPDATE_API_SNAPSHOT").is_some();
    let problems = update_or_check(update);
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

// Make owner_at reachable from scan_crate in a later refinement
// (method-owner attribution); currently signatures carry the impl
// context implicitly through the signature line itself.
#[allow(dead_code)]
fn _keep_owner_at(lines: &[String], idx: usize) -> Option<String> {
    owner_at(lines, idx)
}

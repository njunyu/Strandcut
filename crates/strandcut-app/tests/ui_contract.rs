//! UI contract guard (docs/component-engineering.md § token/contract
//! batches): machine-checked contracts for the Slint UI.
//!
//! 1. Design tokens: `ui/tokens.json` is the single source.
//!    `ui/theme.slint` and `docs/design-tokens.md` are generated from
//!    it and must match byte for byte; every `text` token is audited
//!    against all text surfaces and every `graphic` token against its
//!    declared surfaces at the WCAG thresholds stored in the same file.
//! 2. Component manifest: `ui/components/manifest.json` must match the
//!    exported components in `ui/components/*.slint` bidirectionally
//!    (names, inheritance, properties with types/direction/defaults,
//!    callbacks with argument types).
//! 3. API snapshot: `ui/components/component-api.snapshot` is generated
//!    from the manifest; a diff is an API change and must be made
//!    deliberately (breaking changes go into CHANGELOG.md).
//! 4. API docs: `docs/components.md` is generated from the manifest.
//! 5. Gallery coverage: every `base` component in the manifest is
//!    instantiated by `ui/gallery.slint`.
//!
//! Regenerate the generated files:
//! `STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract`

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    manifest_dir().join("../..")
}

fn update_mode() -> bool {
    std::env::var("STRANDCUT_UPDATE_UI_CONTRACT").as_deref() == Ok("1")
}

// ---------------------------------------------------------------------
// Design tokens
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ColorToken {
    name: String,
    value: String,
    role: String,
    mutability: Option<String>,
    on: Vec<String>,
    usage: String,
}

#[derive(Debug, Clone)]
struct LengthToken {
    name: String,
    value: String,
    usage: String,
}

struct TokenSet {
    color_sections: Vec<(String, Vec<ColorToken>)>,
    length_section: (String, Vec<LengthToken>),
    text_surfaces: Vec<String>,
    extra_pairs: Vec<(String, String, String)>,
    thresholds: BTreeMap<String, f64>,
}

fn obj<'a>(value: &'a Value, key: &str, what: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("{what}: missing `{key}`"))
}

fn str_field<'a>(value: &'a Value, key: &str, what: &str) -> &'a str {
    obj(value, key, what)
        .as_str()
        .unwrap_or_else(|| panic!("{what}: `{key}` must be a string"))
}

fn load_tokens() -> TokenSet {
    let path = manifest_dir().join("ui/tokens.json");
    let raw = fs::read_to_string(&path).expect("read ui/tokens.json");
    let json: Value = serde_json::from_str(&raw).expect("parse ui/tokens.json");

    let contrast = obj(&json, "contrast", "tokens");
    let mut thresholds = BTreeMap::new();
    for (kind, value) in obj(contrast, "thresholds", "contrast")
        .as_object()
        .expect("contrast.thresholds must be an object")
    {
        thresholds.insert(
            kind.clone(),
            value
                .as_f64()
                .unwrap_or_else(|| panic!("threshold `{kind}` must be a number")),
        );
    }
    let text_surfaces = obj(contrast, "text_surfaces", "contrast")
        .as_array()
        .expect("contrast.text_surfaces must be an array")
        .iter()
        .map(|v| v.as_str().expect("surface name").to_string())
        .collect();
    let extra_pairs = obj(contrast, "extra_pairs", "contrast")
        .as_array()
        .expect("contrast.extra_pairs must be an array")
        .iter()
        .map(|p| {
            (
                str_field(p, "fg", "extra_pairs").to_string(),
                str_field(p, "bg", "extra_pairs").to_string(),
                str_field(p, "kind", "extra_pairs").to_string(),
            )
        })
        .collect();

    let mut color_sections = Vec::new();
    for section in obj(&json, "colors", "tokens")
        .as_array()
        .expect("colors must be an array")
    {
        let title = str_field(section, "section", "color section").to_string();
        let mut tokens = Vec::new();
        for t in obj(section, "tokens", "color section")
            .as_array()
            .expect("section tokens must be an array (ordered)")
        {
            let name = str_field(t, "name", "color token");
            tokens.push(ColorToken {
                name: name.to_string(),
                value: str_field(t, "value", name).to_string(),
                role: str_field(t, "role", name).to_string(),
                mutability: t
                    .get("mutability")
                    .and_then(|m| m.as_str())
                    .map(str::to_string),
                on: t
                    .get("on")
                    .and_then(|o| o.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .map(|v| v.as_str().expect("graphic surface name").to_string())
                            .collect()
                    })
                    .unwrap_or_default(),
                usage: str_field(t, "usage", name).to_string(),
            });
        }
        color_sections.push((title, tokens));
    }

    let lengths = obj(&json, "lengths", "tokens");
    let length_title = str_field(lengths, "section", "lengths").to_string();
    let mut length_tokens = Vec::new();
    for t in obj(lengths, "tokens", "lengths")
        .as_array()
        .expect("length tokens must be an array (ordered)")
    {
        let name = str_field(t, "name", "length token");
        length_tokens.push(LengthToken {
            name: name.to_string(),
            value: str_field(t, "value", name).to_string(),
            usage: str_field(t, "usage", name).to_string(),
        });
    }

    TokenSet {
        color_sections,
        length_section: (length_title, length_tokens),
        text_surfaces,
        extra_pairs,
        thresholds,
    }
}

impl TokenSet {
    fn colors(&self) -> impl Iterator<Item = &ColorToken> {
        self.color_sections.iter().flat_map(|(_, ts)| ts.iter())
    }

    fn color(&self, name: &str) -> Option<&ColorToken> {
        self.colors().find(|t| t.name == name)
    }
}

fn is_kebab(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_hex_color(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('#') else {
        return false;
    };
    (rest.len() == 6 || rest.len() == 8) && rest.chars().all(|c| c.is_ascii_hexdigit())
}

fn is_length_px(value: &str) -> bool {
    value
        .strip_suffix("px")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn parse_opaque_hex(value: &str) -> Option<(f64, f64, f64)> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let channel =
        |i: usize| f64::from(u8::from_str_radix(&hex[i..i + 2], 16).expect("hex digit")) / 255.0;
    Some((channel(0), channel(2), channel(4)))
}

fn luminance(value: &str) -> Option<f64> {
    let (r, g, b) = parse_opaque_hex(value)?;
    let linear = |c: f64| {
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b))
}

fn contrast_ratio(fg: &str, bg: &str) -> Option<f64> {
    let a = luminance(fg)?;
    let b = luminance(bg)?;
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    Some((hi + 0.05) / (lo + 0.05))
}

#[derive(Debug)]
struct ContrastRow {
    fg: String,
    bg: String,
    kind: String,
    threshold: f64,
    ratio: f64,
}

impl ContrastRow {
    fn passes(&self) -> bool {
        self.ratio + 1e-9 >= self.threshold
    }
}

/// Validate token metadata and compute every required contrast pair.
/// Fails (returns Err) on malformed metadata or an unresolvable pair;
/// threshold misses are reported via `ContrastRow::passes`.
fn validate_tokens(tokens: &TokenSet) -> Result<Vec<ContrastRow>, String> {
    let mut problems = Vec::new();
    let allowed_roles = ["surface", "accent", "border", "text", "graphic", "domain"];
    let mut seen = BTreeSet::new();
    for color in tokens.colors() {
        if !is_kebab(&color.name) {
            problems.push(format!("token `{}` is not kebab-case", color.name));
        }
        if !seen.insert(color.name.clone()) {
            problems.push(format!("duplicate token `{}`", color.name));
        }
        if !is_hex_color(&color.value) {
            problems.push(format!(
                "token `{}` has invalid colour value `{}`",
                color.name, color.value
            ));
        }
        if !allowed_roles.contains(&color.role.as_str()) {
            problems.push(format!(
                "token `{}` has unknown role `{}`",
                color.name, color.role
            ));
        }
        if let Some(mutability) = &color.mutability {
            if mutability != "in-out" {
                problems.push(format!(
                    "token `{}` has unsupported mutability `{mutability}`",
                    color.name
                ));
            }
        }
        if color.usage.trim().is_empty() {
            problems.push(format!("token `{}` has no usage description", color.name));
        }
        if color.role == "graphic" && color.on.is_empty() {
            problems.push(format!(
                "graphic token `{}` must declare at least one `on` surface",
                color.name
            ));
        }
        if color.role != "graphic" && !color.on.is_empty() {
            problems.push(format!(
                "token `{}` declares `on` surfaces but its role is `{}` (only graphic tokens use `on`)",
                color.name, color.role
            ));
        }
    }
    for (_, lengths) in [&tokens.length_section] {
        for length in lengths {
            if !is_kebab(&length.name) {
                problems.push(format!("length token `{}` is not kebab-case", length.name));
            }
            if !seen.insert(length.name.clone()) {
                problems.push(format!("duplicate token `{}`", length.name));
            }
            if !is_length_px(&length.value) {
                problems.push(format!(
                    "length token `{}` has invalid value `{}` (expected <n>px)",
                    length.name, length.value
                ));
            }
            if length.usage.trim().is_empty() {
                problems.push(format!(
                    "length token `{}` has no usage description",
                    length.name
                ));
            }
        }
    }
    for surface in &tokens.text_surfaces {
        match tokens.color(surface) {
            Some(t) if t.role == "surface" => {
                if parse_opaque_hex(&t.value).is_none() {
                    problems.push(format!(
                        "text surface `{surface}` must be an opaque #rrggbb colour (is `{}`)",
                        t.value
                    ));
                }
            }
            Some(t) => problems.push(format!(
                "text surface `{surface}` must have role `surface` (is `{}`)",
                t.role
            )),
            None => problems.push(format!("text surface `{surface}` is not a declared token")),
        }
    }
    for kind in ["text", "graphic"] {
        if !tokens.thresholds.contains_key(kind) {
            problems.push(format!("contrast threshold `{kind}` is missing"));
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }

    let mut rows = Vec::new();
    let mut push = |fg: &str, bg: &str, kind: &str, problems: &mut Vec<String>| {
        let threshold = *tokens
            .thresholds
            .get(kind)
            .expect("threshold checked above");
        let fg_token = tokens.color(fg).expect("pair fg checked");
        let bg_token = tokens.color(bg).expect("pair bg checked");
        match contrast_ratio(&fg_token.value, &bg_token.value) {
            Some(ratio) => rows.push(ContrastRow {
                fg: fg.to_string(),
                bg: bg.to_string(),
                kind: kind.to_string(),
                threshold,
                ratio,
            }),
            None => problems.push(format!(
                "pair {fg} on {bg} ({kind}): both colours must be opaque #rrggbb"
            )),
        }
    };

    for color in tokens.colors() {
        if color.role == "text" {
            for surface in &tokens.text_surfaces {
                if surface != &color.name {
                    push(&color.name, surface, "text", &mut problems);
                }
            }
        }
        if color.role == "graphic" {
            for surface in &color.on {
                match tokens.color(surface) {
                    None => problems.push(format!(
                        "graphic token `{}` references unknown surface `{surface}`",
                        color.name
                    )),
                    Some(_) => push(&color.name, surface, "graphic", &mut problems),
                }
            }
        }
    }
    for (fg, bg, kind) in &tokens.extra_pairs {
        if tokens.color(fg).is_none() {
            problems.push(format!("extra pair fg `{fg}` is not a declared token"));
            continue;
        }
        if tokens.color(bg).is_none() {
            problems.push(format!("extra pair bg `{bg}` is not a declared token"));
            continue;
        }
        push(fg, bg, kind, &mut problems);
    }
    if problems.is_empty() {
        Ok(rows)
    } else {
        Err(problems.join("\n"))
    }
}

fn render_theme(tokens: &TokenSet) -> String {
    let mut out = String::new();
    out.push_str(
        "// GENERATED FILE — do not edit by hand. Source: ui/tokens.json\n\
         // Regenerate: STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract\n\
         // Design tokens: the single source for color, spacing, font\n\
         // size, radius and icon size in the UI. No .slint file outside\n\
         // this one may hardcode a color (enforced by\n\
         // scripts/check-ui-tokens.sh + tests/ui_contract.rs).\n\
         // Geometry that must match Rust (track row 44px, ruler 22px,\n\
         // gutter 140px) lives in geometry.rs and is mirrored where\n\
         // used, not tokenized here.\n\
         export global Theme {\n",
    );
    for (section, colors) in &tokens.color_sections {
        out.push_str(&format!("    // {section}\n"));
        for color in colors {
            let mutability = color.mutability.as_deref().unwrap_or("out");
            out.push_str(&format!(
                "    {mutability} property <color> {}: {};\n",
                color.name, color.value
            ));
        }
    }
    let (length_title, lengths) = &tokens.length_section;
    out.push_str(&format!("    // {length_title}\n"));
    for length in lengths {
        out.push_str(&format!(
            "    out property <length> {}: {};\n",
            length.name, length.value
        ));
    }
    out.push_str("}\n");
    out
}

fn render_design_tokens(tokens: &TokenSet, rows: &[ContrastRow]) -> String {
    let mut out = String::new();
    out.push_str(
        "<!-- GENERATED FILE — do not edit by hand. Source: crates/strandcut-app/ui/tokens.json\n\
             Regenerate: STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract -->\n\n",
    );
    out.push_str("# Design tokens\n\n");
    out.push_str(
        "`crates/strandcut-app/ui/tokens.json` is the single source. `ui/theme.slint` and this\n\
         document are generated from it. `crates/strandcut-app/tests/ui_contract.rs` fails when\n\
         either output is stale or when any declared contrast pair drops below its threshold.\n\n",
    );
    out.push_str(
        "## Colour tokens\n\n| Token | Value | Role | Usage |\n| --- | --- | --- | --- |\n",
    );
    for color in tokens.colors() {
        let role = match &color.mutability {
            Some(m) => format!("{} ({m})", color.role),
            None => color.role.clone(),
        };
        out.push_str(&format!(
            "| `{}` | `{}` | {} | {} |\n",
            color.name, color.value, role, color.usage
        ));
    }
    let (length_title, lengths) = &tokens.length_section;
    out.push_str(&format!("\n## Length tokens — {length_title}\n\n"));
    out.push_str("| Token | Value | Usage |\n| --- | --- | --- |\n");
    for length in lengths {
        out.push_str(&format!(
            "| `{}` | `{}` | {} |\n",
            length.name, length.value, length.usage
        ));
    }
    out.push_str("\n## Contrast audit\n\n");
    out.push_str(
        "Thresholds: text 4.5:1 (WCAG AA small text), graphic 3.0:1 (WCAG non-text).\n\
         Every `text` role token is audited against every text surface\n",
    );
    out.push_str(&format!(
        "(`{}`); every `graphic` token against the `on` surfaces declared next to it.\n\n",
        tokens.text_surfaces.join("`, `")
    ));
    out.push_str("| Foreground | Background | Kind | Threshold | Ratio | Result |\n| --- | --- | --- | --- | --- | --- |\n");
    for row in rows {
        out.push_str(&format!(
            "| `{}` | `{}` | {} | {:.1}:1 | {:.2}:1 | {} |\n",
            row.fg,
            row.bg,
            row.kind,
            row.threshold,
            row.ratio,
            if row.passes() { "pass" } else { "FAIL" }
        ));
    }
    out
}

#[test]
fn design_tokens_are_generated_and_pass_contrast() {
    let tokens = load_tokens();
    let rows = validate_tokens(&tokens).unwrap_or_else(|e| panic!("ui/tokens.json:\n{e}"));

    let failures: Vec<String> = rows
        .iter()
        .filter(|r| !r.passes())
        .map(|r| {
            format!(
                "{} on {} ({}) = {:.2}:1 < {:.1}:1",
                r.fg, r.bg, r.kind, r.ratio, r.threshold
            )
        })
        .collect();

    let theme = render_theme(&tokens);
    let doc = render_design_tokens(&tokens, &rows);
    let theme_path = manifest_dir().join("ui/theme.slint");
    let doc_path = repo_root().join("docs/design-tokens.md");
    if update_mode() {
        fs::write(&theme_path, &theme).expect("write ui/theme.slint");
        fs::write(&doc_path, &doc).expect("write docs/design-tokens.md");
    }

    assert!(
        failures.is_empty(),
        "WCAG contrast failures in ui/tokens.json:\n{}",
        failures.join("\n")
    );
    assert_eq!(
        fs::read_to_string(&theme_path).expect("read ui/theme.slint"),
        theme,
        "ui/theme.slint is stale; regenerate with \
         STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract"
    );
    assert_eq!(
        fs::read_to_string(&doc_path).expect("read docs/design-tokens.md"),
        doc,
        "docs/design-tokens.md is stale; regenerate with \
         STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract"
    );
}

// ---------------------------------------------------------------------
// Component manifest
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct PropDecl {
    name: String,
    ty: String,
    io: String,
    default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallbackDecl {
    name: String,
    args: Vec<String>,
}

struct ManifestComponent {
    name: String,
    category: String,
    file: String,
    stability: String,
    inherits: Option<String>,
    summary: String,
    props: Vec<PropDecl>,
    callbacks: Vec<CallbackDecl>,
    states: Vec<String>,
    a11y_role: Option<String>,
    a11y_attributes: Vec<String>,
}

#[derive(Debug)]
struct SourceComponent {
    name: String,
    file: String,
    inherits: Option<String>,
    props: Vec<PropDecl>,
    callbacks: Vec<CallbackDecl>,
}

fn load_manifest() -> Vec<ManifestComponent> {
    let path = manifest_dir().join("ui/components/manifest.json");
    let raw = fs::read_to_string(&path).expect("read ui/components/manifest.json");
    let json: Value = serde_json::from_str(&raw).expect("parse ui/components/manifest.json");
    obj(&json, "components", "manifest")
        .as_array()
        .expect("manifest.components must be an array")
        .iter()
        .map(|c| {
            let name = str_field(c, "name", "component").to_string();
            let props = c
                .get("props")
                .and_then(|p| p.as_array())
                .map(|items| {
                    items
                        .iter()
                        .map(|p| PropDecl {
                            name: str_field(p, "name", &name).to_string(),
                            ty: str_field(p, "type", &name).to_string(),
                            io: str_field(p, "io", &name).to_string(),
                            default: p
                                .get("default")
                                .and_then(|d| d.as_str())
                                .map(str::trim)
                                .map(str::to_string),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let callbacks = c
                .get("callbacks")
                .and_then(|p| p.as_array())
                .map(|items| {
                    items
                        .iter()
                        .map(|cb| CallbackDecl {
                            name: str_field(cb, "name", &name).to_string(),
                            args: cb
                                .get("args")
                                .and_then(|a| a.as_array())
                                .map(|args| {
                                    args.iter()
                                        .map(|a| a.as_str().expect("callback arg").to_string())
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let a11y = c.get("a11y").unwrap_or(&Value::Null);
            ManifestComponent {
                name,
                category: str_field(c, "category", "component").to_string(),
                file: str_field(c, "file", "component").to_string(),
                stability: str_field(c, "stability", "component").to_string(),
                inherits: c
                    .get("inherits")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                summary: str_field(c, "summary", "component").to_string(),
                props,
                callbacks,
                states: c
                    .get("states")
                    .and_then(|s| s.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .map(|s| s.as_str().expect("state name").to_string())
                            .collect()
                    })
                    .unwrap_or_default(),
                a11y_role: a11y
                    .get("role")
                    .and_then(|r| r.as_str())
                    .map(str::to_string),
                a11y_attributes: a11y
                    .get("attributes")
                    .and_then(|a| a.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .map(|a| a.as_str().expect("a11y attribute").to_string())
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect()
}

fn strip_line_comment(line: &str) -> &str {
    match line.find("//") {
        Some(pos) => &line[..pos],
        None => line,
    }
}

fn brace_delta(line: &str) -> i32 {
    let opens = line.chars().filter(|c| *c == '{').count() as i32;
    let closes = line.chars().filter(|c| *c == '}').count() as i32;
    opens - closes
}

fn parse_props(body: &str) -> Vec<PropDecl> {
    let mut props = Vec::new();
    let mut depth = 0i32;
    for raw in body.lines() {
        if depth == 0 {
            let line = strip_line_comment(raw).trim();
            for (prefix, io) in [
                ("in-out property <", "in-out"),
                ("in property <", "in"),
                ("out property <", "out"),
            ] {
                let Some(rest) = line.strip_prefix(prefix) else {
                    continue;
                };
                let Some(gt) = rest.find('>') else { continue };
                let ty = rest[..gt].trim().to_string();
                let decl = rest[gt + 1..].trim().trim_end_matches(';').trim();
                let (name, default) = match decl.find(':') {
                    Some(colon) => (
                        decl[..colon].trim().to_string(),
                        Some(decl[colon + 1..].trim().to_string()),
                    ),
                    None => (decl.to_string(), None),
                };
                props.push(PropDecl {
                    name,
                    ty,
                    io: io.to_string(),
                    default,
                });
            }
        }
        depth += brace_delta(raw);
    }
    props
}

fn parse_callbacks(body: &str) -> Vec<CallbackDecl> {
    let mut callbacks = Vec::new();
    let mut depth = 0i32;
    for raw in body.lines() {
        if depth == 0 {
            let line = strip_line_comment(raw).trim();
            if let Some(rest) = line.strip_prefix("callback ") {
                let rest = rest.trim_end_matches(';').trim();
                if let Some(open) = rest.find('(') {
                    let Some(close) = rest[open + 1..].find(')') else {
                        callbacks.push(CallbackDecl {
                            name: rest.to_string(),
                            args: Vec::new(),
                        });
                        continue;
                    };
                    let name = rest[..open].trim().to_string();
                    let args_raw = rest[open + 1..open + 1 + close].trim();
                    let args = if args_raw.is_empty() {
                        Vec::new()
                    } else {
                        args_raw.split(',').map(|a| a.trim().to_string()).collect()
                    };
                    callbacks.push(CallbackDecl { name, args });
                }
            }
        }
        depth += brace_delta(raw);
    }
    callbacks
}

fn find_line_start(text: &str, needle: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with(needle) {
            return Some(offset + (line.len() - trimmed.len()));
        }
        offset += line.len();
    }
    None
}

fn parse_exported_components(file: &str, source: &str) -> Vec<SourceComponent> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(pos) = find_line_start(rest, "export component ") {
        let after = &rest[pos + "export component ".len()..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let Some(open) = after.find('{') else { break };
        let header = &after[..open];
        let inherits = header
            .split_once("inherits")
            .map(|(_, base)| base.trim().to_string());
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
        let body = &after[open + 1..end];
        out.push(SourceComponent {
            name,
            file: file.to_string(),
            inherits: inherits.filter(|b| !b.is_empty()),
            props: parse_props(body),
            callbacks: parse_callbacks(body),
        });
        rest = &after[end..];
    }
    out
}

fn source_components() -> Vec<SourceComponent> {
    let dir = manifest_dir().join("ui/components");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read ui/components")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "slint"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let stem = path.file_name().unwrap().to_string_lossy().to_string();
        let rel = format!("components/{stem}");
        let source = fs::read_to_string(&path).expect("read component file");
        out.extend(parse_exported_components(&rel, &source));
    }
    out
}

fn compare_props(
    what: &str,
    manifest: &[PropDecl],
    source: &[PropDecl],
    problems: &mut Vec<String>,
) {
    let m: BTreeMap<&str, &PropDecl> = manifest.iter().map(|p| (p.name.as_str(), p)).collect();
    let s: BTreeMap<&str, &PropDecl> = source.iter().map(|p| (p.name.as_str(), p)).collect();
    for (name, prop) in &m {
        match s.get(name) {
            None => problems.push(format!(
                "{what}: manifest declares property `{name}` that the source does not declare"
            )),
            Some(actual) => {
                if actual.ty != prop.ty || actual.io != prop.io || actual.default != prop.default {
                    problems.push(format!(
                        "{what}: property `{name}` mismatch — manifest `{} {} {name}` default={:?}, \
                         source `{} {} {name}` default={:?}",
                        prop.io, prop.ty, prop.default, actual.io, actual.ty, actual.default
                    ));
                }
            }
        }
    }
    for name in s.keys() {
        if !m.contains_key(name) {
            problems.push(format!(
                "{what}: source declares property `{name}` that the manifest is missing"
            ));
        }
    }
}

fn compare_callbacks(
    what: &str,
    manifest: &[CallbackDecl],
    source: &[CallbackDecl],
    problems: &mut Vec<String>,
) {
    let m: BTreeMap<&str, &CallbackDecl> = manifest.iter().map(|c| (c.name.as_str(), c)).collect();
    let s: BTreeMap<&str, &CallbackDecl> = source.iter().map(|c| (c.name.as_str(), c)).collect();
    for (name, cb) in &m {
        match s.get(name) {
            None => problems.push(format!(
                "{what}: manifest declares callback `{name}` that the source does not declare"
            )),
            Some(actual) if actual.args != cb.args => problems.push(format!(
                "{what}: callback `{name}` argument mismatch — manifest {:?}, source {:?}",
                cb.args, actual.args
            )),
            _ => {}
        }
    }
    for name in s.keys() {
        if !m.contains_key(name) {
            problems.push(format!(
                "{what}: source declares callback `{name}` that the manifest is missing"
            ));
        }
    }
}

#[test]
fn component_manifest_matches_source() {
    let manifest = load_manifest();
    let sources = source_components();
    let mut problems = Vec::new();

    let allowed_categories = ["base"];
    let allowed_stability = ["stable", "experimental", "deprecated"];
    let allowed_states = [
        "hover",
        "pressed",
        "focus",
        "disabled",
        "selected",
        "delegated",
        "dragged",
        "expanded",
    ];
    let allowed_roles = ["button", "tab", "slider"];

    let mut manifest_names = BTreeSet::new();
    for component in &manifest {
        let what = &component.name;
        if !manifest_names.insert(component.name.clone()) {
            problems.push(format!("{what}: duplicate manifest entry"));
        }
        if !allowed_categories.contains(&component.category.as_str()) {
            problems.push(format!("{what}: unknown category `{}`", component.category));
        }
        if !allowed_stability.contains(&component.stability.as_str()) {
            problems.push(format!(
                "{what}: unknown stability `{}`",
                component.stability
            ));
        }
        if component.summary.trim().is_empty() {
            problems.push(format!("{what}: summary is empty"));
        }
        if component.states.contains(&"focus".to_string()) && component.a11y_role.is_none() {
            problems.push(format!(
                "{what}: declares a focus state but no accessible role"
            ));
        }
        for state in &component.states {
            if !allowed_states.contains(&state.as_str()) {
                problems.push(format!("{what}: unknown state `{state}`"));
            }
        }
        if let Some(role) = &component.a11y_role {
            if !allowed_roles.contains(&role.as_str()) {
                problems.push(format!("{what}: unknown accessible role `{role}`"));
            }
        }
        for attr in &component.a11y_attributes {
            if !attr.starts_with("accessible-") {
                problems.push(format!(
                    "{what}: accessibility attribute `{attr}` is not an accessible-* property"
                ));
            }
        }

        let Some(source) = sources.iter().find(|s| s.name == component.name) else {
            problems.push(format!(
                "{what}: exported in the manifest but not found in the sources"
            ));
            continue;
        };
        if source.file != component.file {
            problems.push(format!(
                "{what}: file mismatch — manifest `{}`, source `{}`",
                component.file, source.file
            ));
        }
        if source.inherits != component.inherits {
            problems.push(format!(
                "{what}: inherits mismatch — manifest {:?}, source {:?}",
                component.inherits, source.inherits
            ));
        }
        compare_props(what, &component.props, &source.props, &mut problems);
        compare_callbacks(what, &component.callbacks, &source.callbacks, &mut problems);
    }
    let mut source_names = BTreeSet::new();
    for source in &sources {
        if !source_names.insert(source.name.clone()) {
            problems.push(format!(
                "{}: exported twice ({} and another file)",
                source.name, source.file
            ));
        }
        if !manifest_names.contains(&source.name) {
            problems.push(format!(
                "{}: exported in {} but missing from ui/components/manifest.json",
                source.name, source.file
            ));
        }
    }

    assert!(
        problems.is_empty(),
        "component manifest / source contract violations:\n{}",
        problems.join("\n")
    );
}

fn render_api_snapshot(components: &[ManifestComponent]) -> String {
    let mut out = String::new();
    out.push_str(
        "# Component API snapshot — GENERATED from ui/components/manifest.json.\n\
         # A diff is an API change: regenerate deliberately with\n\
         #   STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract\n\
         # and record breaking changes in CHANGELOG.md (docs/ui-components.md).\n",
    );
    for component in components {
        let inherits = component.inherits.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "{} [{}] inherits {} ({}, {})\n",
            component.name, component.file, inherits, component.category, component.stability
        ));
        for prop in &component.props {
            let default = match &prop.default {
                Some(d) => format!(" = {d}"),
                None => String::new(),
            };
            out.push_str(&format!(
                "  {} {} {}{}\n",
                prop.io, prop.ty, prop.name, default
            ));
        }
        for callback in &component.callbacks {
            out.push_str(&format!(
                "  callback {}({})\n",
                callback.name,
                callback.args.join(", ")
            ));
        }
    }
    out
}

#[test]
fn component_api_snapshot_is_current() {
    let manifest = load_manifest();
    let expected = render_api_snapshot(&manifest);
    let path = manifest_dir().join("ui/components/component-api.snapshot");
    if update_mode() {
        fs::write(&path, &expected).expect("write component-api.snapshot");
    }
    let actual = fs::read_to_string(&path).expect("read ui/components/component-api.snapshot");
    assert_eq!(
        actual, expected,
        "component API snapshot is stale — this is an API change. Review it as breaking or \
         additive, regenerate with STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app \
         --test ui_contract, and record breaking changes in CHANGELOG.md"
    );
}

fn render_component_docs(components: &[ManifestComponent]) -> String {
    let mut out = String::new();
    out.push_str(
        "<!-- GENERATED FILE — do not edit by hand. Source: crates/strandcut-app/ui/components/manifest.json\n\
             Regenerate: STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract -->\n\n",
    );
    out.push_str("# Component API reference\n\n");
    out.push_str(
        "`crates/strandcut-app/ui/components/manifest.json` is the component contract; this\n\
         document is generated from it. Every entry is verified against its Slint source by\n\
         `crates/strandcut-app/tests/ui_contract.rs`, and the API snapshot\n\
         `crates/strandcut-app/ui/components/component-api.snapshot` guards breaking changes.\n\
         Conventions and change governance: [ui-components.md](ui-components.md).\n",
    );
    for component in components {
        let inherits = component
            .inherits
            .as_deref()
            .map(|b| format!(" · inherits `{b}`"))
            .unwrap_or_default();
        out.push_str(&format!("\n## {}\n\n", component.name));
        out.push_str(&format!(
            "`{}`{} · {} · {}\n\n{}\n\n",
            component.file, inherits, component.category, component.stability, component.summary
        ));
        if component.props.is_empty() {
            out.push_str("No declared properties.\n\n");
        } else {
            out.push_str("| Property | Type | Direction | Default |\n| --- | --- | --- | --- |\n");
            for prop in &component.props {
                let default = prop.default.as_deref().unwrap_or("—");
                out.push_str(&format!(
                    "| `{}` | `{}` | {} | `{}` |\n",
                    prop.name, prop.ty, prop.io, default
                ));
            }
            out.push('\n');
        }
        if component.callbacks.is_empty() {
            out.push_str("No callbacks.\n\n");
        } else {
            out.push_str("| Callback | Arguments |\n| --- | --- |\n");
            for callback in &component.callbacks {
                let args = if callback.args.is_empty() {
                    "—".to_string()
                } else {
                    callback.args.join(", ")
                };
                out.push_str(&format!("| `{}` | {} |\n", callback.name, args));
            }
            out.push('\n');
        }
        out.push_str(&format!("States: {}\n\n", render_states(&component.states)));
        out.push_str(&format!(
            "Accessibility: {}\n",
            render_a11y(component.a11y_role.as_deref(), &component.a11y_attributes)
        ));
    }
    out
}

fn render_states(states: &[String]) -> String {
    if states.is_empty() {
        return "none (non-interactive surface)".to_string();
    }
    if states == ["delegated".to_string()] {
        return "delegated to the std widget".to_string();
    }
    states
        .iter()
        .map(|s| format!("`{s}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_a11y(role: Option<&str>, attributes: &[String]) -> String {
    match (role, attributes.is_empty()) {
        (Some(role), true) => format!("role `{role}`"),
        (Some(role), false) => format!(
            "role `{role}`; attributes {}",
            attributes
                .iter()
                .map(|a| format!("`{a}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        (None, true) => "no own role (scenery or container)".to_string(),
        (None, false) => format!(
            "no own role; attributes {}",
            attributes
                .iter()
                .map(|a| format!("`{a}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[test]
fn component_api_docs_are_current() {
    let manifest = load_manifest();
    let expected = render_component_docs(&manifest);
    let path = repo_root().join("docs/components.md");
    if update_mode() {
        fs::write(&path, &expected).expect("write docs/components.md");
    }
    let actual = fs::read_to_string(&path).expect("read docs/components.md");
    assert_eq!(
        actual, expected,
        "docs/components.md is stale; regenerate with \
         STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract"
    );
}

// ---------------------------------------------------------------------
// Gallery coverage
// ---------------------------------------------------------------------

fn contains_instantiation(source: &str, component: &str) -> bool {
    let needle = format!("{component} {{");
    let mut offset = 0;
    while let Some(pos) = source[offset..].find(&needle) {
        let abs = offset + pos;
        let boundary_ok = abs == 0
            || !source[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if boundary_ok {
            return true;
        }
        offset = abs + 1;
    }
    false
}

#[test]
fn gallery_covers_base_components() {
    let manifest = load_manifest();
    let missing: Vec<String> =
        manifest
            .iter()
            .filter(|c| c.category == "base")
            .filter(|c| {
                ["ui/gallery.slint", "ui/gallery-snapshot.slint"]
                .iter()
                .any(|file| {
                    let source = fs::read_to_string(manifest_dir().join(file)).unwrap_or_else(|e| {
                        panic!("read {file} (component states gallery, feature ui-gallery): {e}")
                    });
                    !contains_instantiation(&source, &c.name)
                })
            })
            .map(|c| c.name.clone())
            .collect();
    assert!(
        missing.is_empty(),
        "ui/gallery.slint and ui/gallery-snapshot.slint must both instantiate every base \
         component from the manifest; missing: {missing:?}"
    );
}

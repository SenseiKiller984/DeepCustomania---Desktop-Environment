//! Documentation generated from the schema: the key reference (used by
//! `neontvctl config keys`, `config.keys` and `DOCS.md`) and the annotated
//! default configuration file (`data/neontv.toml`).

use crate::schema::Config;
use serde::Serialize;
use serde_json::{Map, Value};
use toml_edit::DocumentMut;

/// Documentation for one configuration key.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeyDoc {
    /// Dotted path. `<name>` stands for a user-chosen map key, `[]` for any array element.
    pub path: String,
    /// Human-readable type.
    #[serde(rename = "type")]
    pub kind: String,
    /// True for tables that group other keys.
    pub section: bool,
    /// Built-in default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    pub description: String,
    /// Allowed values for enumerations, with their descriptions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<(String, String)>,
    /// Smallest accepted value of a number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<f64>,
    /// Largest accepted value of a number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<f64>,
}

/// JSON Schema (draft 2020-12) for the whole configuration.
pub fn schema() -> Value {
    schemars::schema_for!(Config).to_value()
}

fn resolve<'a>(node: &'a Value, defs: &'a Map<String, Value>) -> &'a Value {
    match node.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix("#/$defs/")) {
        Some(name) => defs.get(name).map_or(node, |d| resolve(d, defs)),
        None => node,
    }
}

fn description(node: &Value, resolved: &Value) -> String {
    let pick = |v: &Value| {
        let title = v.get("title").and_then(Value::as_str).unwrap_or_default();
        let desc = v.get("description").and_then(Value::as_str).unwrap_or_default();
        match (title.is_empty(), desc.is_empty()) {
            (false, false) => format!("{title} {desc}"),
            (false, true) => title.to_owned(),
            _ => desc.to_owned(),
        }
    };
    let own = pick(node);
    if own.is_empty() { pick(resolved) } else { own }
}

fn enum_values(s: &Value) -> Vec<(String, String)> {
    if let Some(list) = s.get("enum").and_then(Value::as_array) {
        return list.iter().filter_map(Value::as_str).map(|v| (v.to_owned(), String::new())).collect();
    }
    let Some(list) = s.get("oneOf").and_then(Value::as_array) else { return Vec::new() };
    // Variants with doc comments are `{const, description}`; the others are
    // grouped as `{enum: [...]}`; internally tagged enums carry `kind`.
    let mut out = Vec::new();
    for o in list {
        let about = o.get("description").and_then(Value::as_str).unwrap_or_default().to_owned();
        if let Some(c) = o.get("const").and_then(Value::as_str) {
            out.push((c.to_owned(), about));
        } else if let Some(vs) = o.get("enum").and_then(Value::as_array) {
            out.extend(vs.iter().filter_map(Value::as_str).map(|v| (v.to_owned(), about.clone())));
        } else if let Some(c) = o.pointer("/properties/kind/const").and_then(Value::as_str) {
            out.push((c.to_owned(), about));
        }
    }
    out
}

fn type_label(s: &Value, defs: &Map<String, Value>) -> String {
    let s = resolve(s, defs);
    if s.get("format").and_then(Value::as_str) == Some("color") {
        return "color".into();
    }
    if s.get("oneOf").is_some() {
        let tagged = s["oneOf"].as_array().is_some_and(|l| l.iter().any(|o| o.pointer("/properties/kind").is_some()));
        return if tagged { "table (by `kind`)".into() } else { "enum".into() };
    }
    if s.get("enum").is_some() {
        return "enum".into();
    }
    if s.get("properties").is_some() {
        return "table".into();
    }
    let (ty, optional) = match s.get("type") {
        Some(Value::String(t)) => (t.as_str(), false),
        Some(Value::Array(ts)) => {
            let non_null: Vec<&str> = ts.iter().filter_map(Value::as_str).filter(|t| *t != "null").collect();
            (non_null.first().copied().unwrap_or("any"), ts.iter().any(|t| t == "null"))
        }
        _ => ("any", false),
    };
    let base = match ty {
        "array" => match s.get("items") {
            Some(items) => format!("array of {}", type_label(items, defs)),
            None => "array".into(),
        },
        "object" => match s.get("additionalProperties") {
            Some(Value::Bool(true)) | None => "table (free-form)".into(),
            Some(item) => format!("map of {}", type_label(item, defs)),
        },
        "number" => "float".into(),
        other => other.into(),
    };
    if optional { format!("{base} (optional)") } else { base }
}

fn walk(out: &mut Vec<KeyDoc>, path: &str, node: &Value, defs: &Map<String, Value>, default: Option<&Value>) {
    let s = resolve(node, defs);
    let desc = description(node, s);
    let default = default.cloned().or_else(|| node.get("default").cloned());
    let join = |k: &str| {
        let seg = crate::path::ConfigPath::root().key(k).to_string();
        if path.is_empty() { seg } else { format!("{path}.{seg}") }
    };

    if let Some(props) = s.get("properties").and_then(Value::as_object)
        && s.get("oneOf").is_none()
    {
        if !path.is_empty() {
            out.push(KeyDoc {
                path: path.into(),
                kind: "table".into(),
                section: true,
                default: None,
                description: desc,
                values: vec![],
                minimum: None,
                maximum: None,
            });
        }
        for (k, child) in props {
            walk(out, &join(k), child, defs, default.as_ref().and_then(|d| d.get(k)));
        }
        return;
    }
    let kind = type_label(s, defs);
    let values = enum_values(s);
    out.push(KeyDoc {
        path: path.into(),
        kind,
        section: false,
        default,
        description: desc,
        values,
        minimum: None,
        maximum: None,
    });

    // Document the fields of map entries and array elements that are tables.
    let element = if s.get("type").and_then(Value::as_str) == Some("object") {
        s.get("additionalProperties").filter(|a| a.is_object()).map(|a| (format!("{path}.<name>"), a))
    } else if s.get("type").and_then(Value::as_str) == Some("array") {
        s.get("items").map(|i| (format!("{path}[]"), i))
    } else {
        None
    };
    if let Some((p, item)) = element
        && resolve(item, defs).get("properties").is_some()
        && resolve(item, defs).get("oneOf").is_none()
    {
        walk(out, &p, item, defs, None);
    }
}

/// Every key in the schema, in declaration order.
pub fn reference() -> Vec<KeyDoc> {
    let root = schema();
    let defs = root.get("$defs").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut out = Vec::new();
    walk(&mut out, "", &root, &defs, Some(Config::default_value()));
    let limits = crate::validate::limits();
    for d in &mut out {
        if let Some((lo, hi)) = limits.get(&d.path) {
            (d.minimum, d.maximum) = (*lo, *hi);
        }
    }
    out
}

fn compact(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// Markdown key reference grouped by top-level section.
pub fn reference_markdown() -> String {
    let docs = reference();
    let mut md = String::new();
    let mut in_table = false;
    for d in &docs {
        let depth = d.path.matches('.').count();
        if d.section && depth == 0 {
            md.push_str(&format!("\n#### `[{}]`\n\n{}\n\n", d.path, d.description));
            md.push_str("| Key | Type | Default | Description |\n|---|---|---|---|\n");
            in_table = true;
            continue;
        }
        if !in_table {
            // `modes` is a map at the top level, not a struct section.
            md.push_str(&format!("\n#### `[{}]`\n\n{}\n\n", d.path, d.description));
            md.push_str("| Key | Type | Default | Description |\n|---|---|---|---|\n");
            in_table = true;
        }
        if d.section {
            md.push_str(&format!("| **`{}`** | table | | {} |\n", cell(&d.path), cell(&d.description)));
            continue;
        }
        let default = match &d.default {
            Some(v) => {
                let c = compact(v);
                if c.len() <= 48 { format!("`{}`", cell(&c)) } else { "*(see `config get --layer defaults`)*".into() }
            }
            None => String::new(),
        };
        let mut desc = d.description.clone();
        if !d.values.is_empty() {
            let vals: Vec<String> = d
                .values
                .iter()
                .map(|(v, about)| {
                    if about.is_empty() { format!("`{v}`") } else { format!("`{v}` ({})", about.trim_end_matches('.')) }
                })
                .collect();
            desc.push_str(&format!(" Values: {}.", vals.join(", ")));
        }
        match (d.minimum, d.maximum) {
            (Some(lo), Some(hi)) => desc.push_str(&format!(" Range {lo}–{hi}.")),
            (Some(lo), None) => desc.push_str(&format!(" At least {lo}.")),
            _ => {}
        }
        md.push_str(&format!("| `{}` | {} | {} | {} |\n", cell(&d.path), cell(&d.kind), default, cell(&desc)));
        // Top-level non-table keys (only `modes`) end their own table.
        if depth == 0 {
            in_table = false;
        }
    }
    md
}

fn wrap_comment(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.len() + word.len() + 1 > width {
            out.push_str(&format!("# {line}\n"));
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push_str(&format!("# {line}\n"));
    }
    out
}

fn table_at<'a>(t: &'a mut toml_edit::Table, keys: &[String]) -> Option<&'a mut toml_edit::Table> {
    match keys.split_first() {
        None => Some(t),
        Some((k, rest)) => table_at(t.get_mut(k)?.as_table_mut()?, rest),
    }
}

/// The default configuration as commented TOML.
pub fn default_toml_annotated() -> String {
    let plain = toml::to_string_pretty(&Config::default()).expect("defaults serialize to TOML");
    let mut doc: DocumentMut = plain.parse().expect("generated TOML parses");
    for d in reference() {
        if d.path.contains("<name>") || d.path.contains("[]") || d.path.starts_with("modes.") {
            continue;
        }
        let Ok(path) = d.path.parse::<crate::path::ConfigPath>() else { continue };
        let keys: Vec<String> = path
            .segments()
            .iter()
            .filter_map(|s| match s {
                crate::path::Segment::Key(k) => Some(k.clone()),
                crate::path::Segment::Index(_) => None,
            })
            .collect();
        let Some((last, parents)) = keys.split_last() else { continue };
        let Some(table) = table_at(doc.as_table_mut(), parents) else { continue };
        let mut comment = d.description.clone();
        if !d.values.is_empty() {
            let vals: Vec<&str> = d.values.iter().map(|(v, _)| v.as_str()).collect();
            comment.push_str(&format!(" One of: {}.", vals.join(", ")));
        }
        let wrapped = wrap_comment(&comment, 96);
        if d.section || d.path == "modes" {
            if let Some(t) = table.get_mut(last).and_then(|i| i.as_table_mut()) {
                t.decor_mut().set_prefix(format!("\n{wrapped}"));
            }
        } else if let Some(mut key) = table.key_mut(last) {
            key.leaf_decor_mut().set_prefix(wrapped);
        }
    }
    let header = "\
# NeonTV configuration — every key with its built-in default.
#
# Copy what you want to change into ~/.config/neontv/neontv.toml; keys you
# leave out keep their defaults. Edits apply live: the daemon watches this
# file and re-validates on save. Full reference: DOCS.md.
#
# Generated from the schema by `neontvctl config dump --annotated`;
# do not edit data/neontv.toml by hand.
";
    format!("{header}{doc}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo_file(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
    }

    #[test]
    fn every_leaf_is_documented() {
        let docs = reference();
        let undocumented: Vec<&str> =
            docs.iter().filter(|d| d.description.trim().is_empty()).map(|d| d.path.as_str()).collect();
        // Fields of shared helper types document themselves through their parent.
        let allowed = |p: &str| ["top", "right", "bottom", "left"].iter().any(|e| p.ends_with(&format!(".{e}")));
        let missing: Vec<&&str> = undocumented.iter().filter(|p| !allowed(p)).collect();
        assert!(missing.is_empty(), "add doc comments for: {missing:#?}");
        // Every default leaf is documented itself, or lives inside a documented
        // map / free-form value (e.g. `hotkeys.bindings`, `...params`).
        let by_path: std::collections::HashMap<&str, &KeyDoc> = docs.iter().map(|d| (d.path.as_str(), d)).collect();
        for (p, _) in crate::tree::leaves(Config::default_value()) {
            let covered = (0..=p.0.len()).rev().any(|n| {
                let prefix = crate::path::ConfigPath(p.0[..n].to_vec()).to_string();
                by_path.get(prefix.as_str()).is_some_and(|d| n == p.0.len() || !d.section)
            });
            assert!(covered, "{p} missing from reference");
        }
    }

    #[test]
    fn annotated_default_parses_back_to_defaults() {
        let text = default_toml_annotated();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed, Config::default());
        assert!(text.contains("# Tiles per row."));
    }

    /// `NEONTV_BLESS=1 cargo test -p neontv-config` regenerates the files.
    #[test]
    fn generated_files_are_current() {
        let bless = std::env::var_os("NEONTV_BLESS").is_some();

        let sample = repo_file("data/neontv.toml");
        let want = default_toml_annotated();
        if bless {
            std::fs::create_dir_all(sample.parent().unwrap()).unwrap();
            std::fs::write(&sample, &want).unwrap();
        }
        let have = std::fs::read_to_string(&sample).unwrap_or_default();
        assert!(have == want, "data/neontv.toml is stale; run NEONTV_BLESS=1 cargo test -p neontv-config");

        let docs_md = repo_file("DOCS.md");
        let (begin, end) = ("<!-- BEGIN CONFIG REFERENCE -->\n", "<!-- END CONFIG REFERENCE -->");
        let text = std::fs::read_to_string(&docs_md).unwrap_or_default();
        let (Some(a), Some(b)) = (text.find(begin), text.find(end)) else {
            panic!("DOCS.md must contain the config reference markers");
        };
        let want_block = reference_markdown();
        let current = &text[a + begin.len()..b];
        if bless && current != want_block {
            let new = format!("{}{}{}{}", &text[..a], begin, want_block, &text[b..]);
            std::fs::write(&docs_md, new).unwrap();
        } else {
            assert!(
                current == want_block,
                "DOCS.md reference is stale; run NEONTV_BLESS=1 cargo test -p neontv-config"
            );
        }
    }
}

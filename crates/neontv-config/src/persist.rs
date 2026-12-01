//! Comment- and layout-preserving writes to TOML files.

use crate::path::{ConfigPath, Segment};
use serde_json::Value;
use std::fs;
use std::io;
use std::path::Path;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table};

#[derive(Debug, thiserror::Error)]
pub enum PersistError {
    #[error("{path}: {source}")]
    Io { path: String, source: io::Error },
    #[error("{path} is not valid TOML, refusing to overwrite it: {message}")]
    Parse { path: String, message: String },
    #[error("cannot persist {0}: array indices are not supported here, persist the parent array instead")]
    Indexed(String),
    #[error("cannot persist {path}: {at} is not a table in the file")]
    NotTable { path: String, at: String },
}

/// Convert a JSON value to a TOML value. `null` has no TOML form.
pub fn to_toml_value(v: &Value) -> Option<toml_edit::Value> {
    Some(match v {
        Value::Null => return None,
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64()?.into(),
        },
        Value::String(s) => s.as_str().into(),
        Value::Array(items) => {
            let mut a = Array::new();
            for item in items.iter().filter_map(to_toml_value) {
                a.push(item);
            }
            a.into()
        }
        Value::Object(m) => {
            let mut t = InlineTable::new();
            for (k, item) in m {
                if let Some(item) = to_toml_value(item) {
                    t.insert(k, item);
                }
            }
            t.into()
        }
    })
}

/// Convert a JSON value into an item suitable for a standard table: objects
/// become sub-tables and arrays of objects become `[[array.of.tables]]`.
fn to_item(v: &Value) -> Option<Item> {
    match v {
        Value::Object(m) => {
            let mut t = Table::new();
            for (k, child) in m {
                if let Some(it) = to_item(child) {
                    t.insert(k, it);
                }
            }
            Some(Item::Table(t))
        }
        Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
            let mut aot = ArrayOfTables::new();
            for item in items {
                if let Some(Item::Table(t)) = to_item(item) {
                    aot.push(t);
                }
            }
            Some(Item::ArrayOfTables(aot))
        }
        other => to_toml_value(other).map(Item::Value),
    }
}

fn keys(path: &ConfigPath) -> Result<Vec<&str>, PersistError> {
    path.segments()
        .iter()
        .map(|s| match s {
            Segment::Key(k) => Ok(k.as_str()),
            Segment::Index(_) => Err(PersistError::Indexed(path.to_string())),
        })
        .collect()
}

/// Set (or with `None`, remove) one path in a document.
pub fn set_in_document(doc: &mut DocumentMut, path: &ConfigPath, value: Option<&Value>) -> Result<(), PersistError> {
    let keys = keys(path)?;
    let Some((last, parents)) = keys.split_last() else {
        return Ok(());
    };
    let mut item: &mut Item = doc.as_item_mut();
    for (n, key) in parents.iter().enumerate() {
        let inline_parent = !item.is_table();
        let tl = item
            .as_table_like_mut()
            .ok_or_else(|| PersistError::NotTable { path: path.to_string(), at: keys[..n].join(".") })?;
        let missing = tl.get(key).is_none_or(Item::is_none);
        if missing {
            if value.is_none() {
                return Ok(());
            }
            let fresh = if inline_parent {
                Item::Value(InlineTable::new().into())
            } else {
                let mut t = Table::new();
                t.set_implicit(true);
                Item::Table(t)
            };
            tl.insert(key, fresh);
        }
        item = tl.get_mut(key).expect("just ensured");
    }
    let inline_parent = !item.is_table();
    let tl = item
        .as_table_like_mut()
        .ok_or_else(|| PersistError::NotTable { path: path.to_string(), at: parents.join(".") })?;
    match value {
        None => {
            tl.remove(last);
        }
        Some(v) => {
            let new = if inline_parent { to_toml_value(v).map(Item::Value) } else { to_item(v) };
            match new {
                Some(it) => match tl.get_mut(last) {
                    // Replace in place so the key's comments and the value's
                    // trailing comment survive.
                    Some(existing) if !existing.is_none() => {
                        let decor = existing.as_value().map(|old| old.decor().clone());
                        *existing = it;
                        if let (Some(decor), Some(newv)) = (decor, existing.as_value_mut()) {
                            *newv.decor_mut() = decor;
                        }
                    }
                    _ => {
                        tl.insert(last, it);
                    }
                },
                None => {
                    tl.remove(last);
                }
            }
        }
    }
    Ok(())
}

/// Apply edits to a TOML file, creating it (and its directory) if needed.
/// Existing comments, ordering and formatting are preserved. The write is
/// atomic (temp file + rename).
pub fn edit_file(file: &Path, edits: &[(ConfigPath, Option<Value>)]) -> Result<(), PersistError> {
    let display = file.display().to_string();
    let io_err = |source| PersistError::Io { path: display.clone(), source };
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_err(e)),
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| PersistError::Parse { path: display.clone(), message: e.to_string() })?;
    for (path, value) in edits {
        set_in_document(&mut doc, path, value.as_ref())?;
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(io_err)?;
    }
    let tmp = file.with_extension("toml.neontv-tmp");
    fs::write(&tmp, doc.to_string()).map_err(io_err)?;
    fs::rename(&tmp, file).map_err(io_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(s: &str) -> ConfigPath {
        s.parse().unwrap()
    }

    #[test]
    fn preserves_comments_and_layout() {
        let src = "# my config\n[grid]\n# four is nice\ncolumns = 4 # inline\n\n[theme]\npack = \"x\"\n";
        let mut doc: DocumentMut = src.parse().unwrap();
        set_in_document(&mut doc, &p("grid.rows"), Some(&json!(2))).unwrap();
        set_in_document(&mut doc, &p("grid.columns"), Some(&json!(5))).unwrap();
        set_in_document(&mut doc, &p("theme.overrides.accent"), Some(&json!("#ff00ff"))).unwrap();
        set_in_document(&mut doc, &p(r#"hotkeys.bindings."$leader+X".call"#), Some(&json!("mode.cycle"))).unwrap();
        set_in_document(&mut doc, &p("theme.pack"), None).unwrap();
        let out = doc.to_string();
        assert!(out.contains("# my config"));
        assert!(out.contains("# four is nice"));
        assert!(out.contains("columns = 5"));
        assert!(out.contains("rows = 2"));
        assert!(!out.contains("pack ="));
        assert!(out.contains("\"$leader+X\""), "{out}");
        let back: toml::Value = toml::from_str(&out).unwrap();
        assert_eq!(back["theme"]["overrides"]["accent"].as_str(), Some("#ff00ff"));
        assert_eq!(back["hotkeys"]["bindings"]["$leader+X"]["call"].as_str(), Some("mode.cycle"));
    }

    #[test]
    fn inline_tables_and_arrays() {
        let mut doc: DocumentMut = "grid = { columns = 4 }\n".parse().unwrap();
        set_in_document(&mut doc, &p("grid.margin.top"), Some(&json!(10.5))).unwrap();
        set_in_document(&mut doc, &p("channels.pinned"), Some(&json!([{"id": "a"}, {"id": "b"}]))).unwrap();
        let back: toml::Value = toml::from_str(&doc.to_string()).unwrap();
        assert_eq!(back["grid"]["margin"]["top"].as_float(), Some(10.5));
        assert_eq!(back["channels"]["pinned"][1]["id"].as_str(), Some("b"));
        assert!(set_in_document(&mut doc, &p("channels.pinned[0].id"), Some(&json!("z"))).is_err());
    }

    #[test]
    fn edit_file_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("sub/neontv.toml");
        edit_file(&f, &[(p("general.mode"), Some(json!("expert")))]).unwrap();
        edit_file(&f, &[(p("grid.columns"), Some(json!(5)))]).unwrap();
        let back: toml::Value = toml::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(back["general"]["mode"].as_str(), Some("expert"));
        assert_eq!(back["grid"]["columns"].as_integer(), Some(5));
        fs::write(&f, "not = [valid").unwrap();
        assert!(matches!(edit_file(&f, &[(p("a"), Some(json!(1)))]), Err(PersistError::Parse { .. })));
    }
}

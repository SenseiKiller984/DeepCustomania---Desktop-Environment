//! `theme.xml` support: XML is mapped onto the same structure as TOML.
//! Elements become tables, attributes become keys, and attribute values are
//! typed: numbers, `true`/`false`, and space-separated number lists.

use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Map, Value};

fn typed(raw: &str) -> Value {
    let t = raw.trim();
    if t == "true" || t == "false" {
        return Value::Bool(t == "true");
    }
    if let Ok(i) = t.parse::<i64>() {
        return Value::from(i);
    }
    if let Ok(f) = t.parse::<f64>() {
        return Value::from(f);
    }
    let parts: Vec<&str> = t.split_whitespace().collect();
    if parts.len() > 1 {
        let nums: Option<Vec<f64>> = parts.iter().map(|p| p.parse::<f64>().ok()).collect();
        if let Some(nums) = nums {
            return Value::from(nums);
        }
    }
    Value::String(t.to_owned())
}

/// Parse XML into a JSON tree. The root element's attributes go under the
/// key named after the root element itself (so `<theme name="x">` becomes
/// `{"theme": {"name": "x"}}`), mirroring `[theme]` in TOML.
#[allow(deprecated)] // unescape_value is the simplest correct choice for attribute values
pub fn to_value(text: &str) -> Result<Value, String> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    // Stack of (element name, table).
    let mut stack: Vec<(String, Map<String, Value>)> = vec![(String::new(), Map::new())];
    let mut depth = 0usize;
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => {
                let name: String = AsRef::<str>::as_ref(&e.name()).to_owned();
                let mut table = Map::new();
                for a in e.attributes().flatten() {
                    let k: String = AsRef::<str>::as_ref(&a.key).to_owned();
                    let v = a.unescape_value().map_err(|e| e.to_string())?;
                    table.insert(k, typed(&v));
                }
                depth += 1;
                stack.push((name, table));
            }
            Event::Empty(e) => {
                let name: String = AsRef::<str>::as_ref(&e.name()).to_owned();
                let mut table = Map::new();
                for a in e.attributes().flatten() {
                    let k: String = AsRef::<str>::as_ref(&a.key).to_owned();
                    let v = a.unescape_value().map_err(|e| e.to_string())?;
                    table.insert(k, typed(&v));
                }
                let parent = &mut stack.last_mut().expect("root").1;
                insert(parent, name, Value::Object(table), depth == 0);
            }
            Event::Text(t) => {
                let text = t.xml10_content().into_owned();
                if let Some((_, table)) = stack.last_mut()
                    && !text.trim().is_empty()
                {
                    table.insert("value".into(), typed(&text));
                }
            }
            Event::End(_) => {
                let (name, table) = stack.pop().ok_or("unbalanced XML")?;
                depth -= 1;
                let parent = &mut stack.last_mut().ok_or("unbalanced XML")?.1;
                insert(parent, name, Value::Object(table), depth == 0);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let (_, root) = stack.pop().ok_or("empty XML")?;
    Ok(Value::Object(root))
}

/// Insert a child element. `<color token="accent" value="#fff"/>`-style
/// entries (a `token`/`name` + `value` pair) become `token = value`; a child
/// whose table only has `value` becomes that value.
fn insert(parent: &mut Map<String, Value>, name: String, child: Value, is_root: bool) {
    if is_root {
        // Root element: its attributes form the "<root>" table, its children
        // are top-level sections.
        if let Value::Object(mut m) = child {
            let mut meta = Map::new();
            let keys: Vec<String> = m.keys().cloned().collect();
            for k in keys {
                if !m[&k].is_object() {
                    meta.insert(k.clone(), m.remove(&k).expect("present"));
                }
            }
            parent.insert(name, Value::Object(meta));
            for (k, v) in m {
                parent.insert(k, v);
            }
        }
        return;
    }
    if let Value::Object(m) = &child {
        let key = m.get("token").or_else(|| m.get("name")).and_then(Value::as_str);
        if let (Some(k), Some(v), 2) = (key, m.get("value"), m.len()) {
            parent.insert(k.to_owned(), v.clone());
            return;
        }
        if m.len() == 1
            && let Some(v) = m.get("value")
        {
            parent.insert(name, v.clone());
            return;
        }
    }
    match parent.get_mut(&name) {
        Some(Value::Object(existing)) => {
            if let Value::Object(m) = child {
                existing.extend(m);
            }
        }
        _ => {
            parent.insert(name, child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_xml_like_toml() {
        let v = to_value(
            r##"<?xml version="1.0"?>
            <theme name="Retro" variant="dark" version="1.2">
              <palette accent="#ff0000">
                <color token="background" value="#000000"/>
              </palette>
              <frame image="frames/tile.svg" slice="24 24 24 24"/>
              <sounds tile_hover="sounds/hover.ogg"/>
              <background kind="image" image="bg.png"><particles count="5" size="40"/></background>
            </theme>"##,
        )
        .unwrap();
        assert_eq!(v["theme"], json!({"name": "Retro", "variant": "dark", "version": 1.2}));
        assert_eq!(v["palette"], json!({"accent": "#ff0000", "background": "#000000"}));
        assert_eq!(v["frame"]["slice"], json!([24.0, 24.0, 24.0, 24.0]));
        assert_eq!(v["background"]["particles"]["count"], 5);
        assert_eq!(v["sounds"]["tile_hover"], "sounds/hover.ogg");
    }
}

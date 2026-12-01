//! Operations on JSON configuration trees: deep merge, diff and key checks.

use crate::path::{ConfigPath, Segment};
use serde::Serialize;
use serde_json::Value;

/// Deep-merge `overlay` into `base`: tables merge key by key, everything else
/// (scalars and arrays) is replaced.
pub fn merge(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(existing) => merge(existing, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// `base ⊕ overlay` without mutating either.
pub fn merged(base: &Value, overlay: &Value) -> Value {
    let mut out = base.clone();
    merge(&mut out, overlay);
    out
}

/// One changed leaf in the effective configuration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    /// Dotted path of the changed value.
    pub path: ConfigPath,
    /// Previous value (`null` when the key was added).
    pub old: Value,
    /// New value (`null` when the key was removed).
    pub new: Value,
}

/// Leaf-level differences between two trees. Tables are recursed; arrays and
/// scalars are compared as a whole. Added/removed keys are reported at the key.
pub fn diff(old: &Value, new: &Value) -> Vec<Change> {
    let mut out = Vec::new();
    diff_into(&ConfigPath::root(), old, new, &mut out);
    out
}

fn diff_into(at: &ConfigPath, old: &Value, new: &Value, out: &mut Vec<Change>) {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, av) in a {
                let p = at.clone().key(k.clone());
                match b.get(k) {
                    Some(bv) => diff_into(&p, av, bv, out),
                    None => out.push(Change { path: p, old: av.clone(), new: Value::Null }),
                }
            }
            for (k, bv) in b {
                if !a.contains_key(k) {
                    out.push(Change { path: at.clone().key(k.clone()), old: Value::Null, new: bv.clone() });
                }
            }
        }
        (a, b) if a == b => {}
        (a, b) => out.push(Change { path: at.clone(), old: a.clone(), new: b.clone() }),
    }
}

/// Paths present in `layer` but absent from `reference` (the normalised
/// effective configuration). Tables are recursed; arrays are recursed
/// element-wise when the reference array has the same length.
pub fn unknown_paths(layer: &Value, reference: &Value) -> Vec<ConfigPath> {
    let mut out = Vec::new();
    unknown_into(&ConfigPath::root(), layer, reference, &mut out);
    out
}

fn unknown_into(at: &ConfigPath, layer: &Value, reference: &Value, out: &mut Vec<ConfigPath>) {
    match (layer, reference) {
        (Value::Object(l), Value::Object(r)) => {
            for (k, lv) in l {
                let p = at.clone().key(k.clone());
                match r.get(k) {
                    Some(rv) => unknown_into(&p, lv, rv, out),
                    None => out.push(p),
                }
            }
        }
        (Value::Array(l), Value::Array(r)) if l.len() == r.len() => {
            for (i, (lv, rv)) in l.iter().zip(r).enumerate() {
                unknown_into(&at.clone().index(i), lv, rv, out);
            }
        }
        _ => {}
    }
}

/// Leaves of a tree: tables are recursed (an empty table is a leaf),
/// arrays and scalars are leaves.
pub fn leaves(v: &Value) -> Vec<(ConfigPath, &Value)> {
    fn go<'a>(at: ConfigPath, v: &'a Value, out: &mut Vec<(ConfigPath, &'a Value)>) {
        match v {
            Value::Object(m) if !m.is_empty() => {
                for (k, child) in m {
                    go(at.clone().key(k.clone()), child, out);
                }
            }
            other => out.push((at, other)),
        }
    }
    let mut out = Vec::new();
    if let Value::Object(m) = v
        && m.is_empty()
    {
        return out;
    }
    go(ConfigPath::root(), v, &mut out);
    out
}

/// Remove a set of top-level-anchored paths (used to strip `modes` and
/// `general.mode` from mode overlays).
pub fn strip(v: &mut Value, paths: &[ConfigPath]) {
    for p in paths {
        crate::path::remove(v, p);
    }
}

/// True if the path has an array index segment.
pub fn has_index(p: &ConfigPath) -> bool {
    p.0.iter().any(|s| matches!(s, Segment::Index(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merging() {
        let mut a = json!({"a": {"x": 1, "y": [1, 2]}, "b": 1});
        merge(&mut a, &json!({"a": {"y": [3], "z": 2}, "c": {"d": true}}));
        assert_eq!(a, json!({"a": {"x": 1, "y": [3], "z": 2}, "b": 1, "c": {"d": true}}));
    }

    #[test]
    fn diffing() {
        let old = json!({"a": {"x": 1, "y": [1]}, "gone": 1});
        let new = json!({"a": {"x": 2, "y": [1]}, "added": {"k": 1}});
        let d = diff(&old, &new);
        let paths: Vec<String> = d.iter().map(|c| c.path.to_string()).collect();
        assert_eq!(paths, ["a.x", "gone", "added"]);
        assert_eq!(d[0].old, json!(1));
        assert_eq!(d[0].new, json!(2));
        assert!(diff(&old, &old).is_empty());
    }

    #[test]
    fn unknowns() {
        let reference = json!({"a": {"x": 1}, "list": [{"k": 1}]});
        let layer = json!({"a": {"x": 5, "typo": 1}, "list": [{"k": 2, "bad": 0}], "nope": {}});
        let u: Vec<String> = unknown_paths(&layer, &reference).iter().map(|p| p.to_string()).collect();
        assert_eq!(u, ["a.typo", "list[0].bad", "nope"]);
    }

    #[test]
    fn leaf_listing() {
        let v = json!({"a": {"b": 1, "c": {}}, "d": [1]});
        let l: Vec<String> = leaves(&v).iter().map(|(p, _)| p.to_string()).collect();
        assert_eq!(l, ["a.b", "a.c", "d"]);
        assert!(leaves(&json!({})).is_empty());
    }
}

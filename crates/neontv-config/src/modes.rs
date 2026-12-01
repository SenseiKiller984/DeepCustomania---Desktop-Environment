//! Mode profiles: partial configurations applied while a mode is active.

use crate::path::{self, ConfigPath};
use crate::tree;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use smart_default::SmartDefault;
use std::collections::BTreeMap;

/// A mode profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, SmartDefault)]
#[serde(default)]
pub struct ModeProfile {
    /// One-line summary shown by mode switchers.
    pub description: String,
    /// Icon name for mode switchers.
    pub icon: String,
    /// Mode whose profile is applied first; empty for none.
    pub inherits: String,
    /// Config subtree → mode: copy that subtree from another mode's result (later, deeper paths win).
    pub compose: BTreeMap<String, String>,
    /// Partial configuration applied while this mode is active. May not contain `modes` or `general.mode`.
    pub overrides: Map<String, Value>,
}

const BUILTIN_MODES: &str = include_str!("../defaults/modes.toml");

/// The built-in profiles shipped in `defaults/modes.toml`.
pub fn builtin_modes() -> BTreeMap<String, ModeProfile> {
    toml::from_str(BUILTIN_MODES).expect("built-in modes.toml is valid")
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModeError {
    #[error("unknown mode {0:?}")]
    Unknown(String),
    #[error("mode inheritance cycle: {0}")]
    Cycle(String),
    #[error("mode {mode:?}: invalid compose path {path:?}: {reason}")]
    Compose { mode: String, path: String, reason: String },
}

/// Paths a mode overlay is never allowed to set.
pub fn forbidden_paths() -> [ConfigPath; 2] {
    [ConfigPath::root().key("modes"), ConfigPath::root().key("general").key("mode")]
}

/// Compute the overlay for `name`. `base` is the configuration below the mode
/// layer (defaults ⊕ files); it is needed to evaluate `compose` entries.
pub fn resolve_overlay(modes: &BTreeMap<String, ModeProfile>, name: &str, base: &Value) -> Result<Value, ModeError> {
    let mut stack = Vec::new();
    let mut ov = resolve_inner(modes, name, base, &mut stack)?;
    tree::strip(&mut ov, &forbidden_paths());
    Ok(ov)
}

fn resolve_inner(
    modes: &BTreeMap<String, ModeProfile>,
    name: &str,
    base: &Value,
    stack: &mut Vec<String>,
) -> Result<Value, ModeError> {
    if stack.iter().any(|m| m == name) {
        stack.push(name.to_owned());
        return Err(ModeError::Cycle(stack.join(" → ")));
    }
    let profile = modes.get(name).ok_or_else(|| ModeError::Unknown(name.to_owned()))?;
    stack.push(name.to_owned());

    let mut ov = if profile.inherits.is_empty() {
        Value::Object(Map::new())
    } else {
        resolve_inner(modes, &profile.inherits, base, stack)?
    };

    let mut composed: Vec<(ConfigPath, &String)> = Vec::new();
    for (p, src) in &profile.compose {
        let parsed: ConfigPath = p.parse().map_err(|e: path::PathError| ModeError::Compose {
            mode: name.to_owned(),
            path: p.clone(),
            reason: e.to_string(),
        })?;
        if parsed.is_root() {
            return Err(ModeError::Compose { mode: name.to_owned(), path: p.clone(), reason: "empty path".into() });
        }
        composed.push((parsed, src));
    }
    // Shallow paths first so deeper entries refine them.
    composed.sort_by_key(|(p, _)| p.0.len());
    for (p, src) in composed {
        let src_overlay = resolve_inner(modes, src, base, stack)?;
        let src_effective = tree::merged(base, &src_overlay);
        let value = path::get(&src_effective, &p).cloned().ok_or_else(|| ModeError::Compose {
            mode: name.to_owned(),
            path: p.to_string(),
            reason: "path does not exist".into(),
        })?;
        path::set(&mut ov, &p, value).map_err(|e| ModeError::Compose {
            mode: name.to_owned(),
            path: p.to_string(),
            reason: e.to_string(),
        })?;
    }

    tree::merge(&mut ov, &Value::Object(profile.overrides.clone()));
    stack.pop();
    Ok(ov)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile(v: Value) -> ModeProfile {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn builtins_parse() {
        let m = builtin_modes();
        for name in ["classic", "store", "barebones", "advanced", "expert", "custom"] {
            assert!(m.contains_key(name), "{name}");
        }
        assert_eq!(m["expert"].inherits, "advanced");
    }

    #[test]
    fn inheritance_and_compose() {
        let base = json!({"a": {"x": 1, "y": 1}, "b": {"z": 1}});
        let modes = BTreeMap::from([
            ("one".to_string(), profile(json!({"overrides": {"a": {"x": 2}}}))),
            ("two".to_string(), profile(json!({"inherits": "one", "overrides": {"b": {"z": 3}}}))),
            ("mix".to_string(), profile(json!({"compose": {"a": "two", "a.y": "three"}}))),
            (
                "three".to_string(),
                profile(json!({"overrides": {"a": {"y": 9}, "modes": {}, "general": {"mode": "x"}}})),
            ),
        ]);
        assert_eq!(resolve_overlay(&modes, "two", &base).unwrap(), json!({"a": {"x": 2}, "b": {"z": 3}}));
        // compose copies whole subtrees from each source's effective config; deeper wins.
        assert_eq!(resolve_overlay(&modes, "mix", &base).unwrap(), json!({"a": {"x": 2, "y": 9}}));
        // forbidden keys are stripped.
        assert_eq!(resolve_overlay(&modes, "three", &base).unwrap(), json!({"a": {"y": 9}}));
    }

    #[test]
    fn errors() {
        let base = json!({"a": 1});
        let modes = BTreeMap::from([
            ("loop1".to_string(), profile(json!({"inherits": "loop2"}))),
            ("loop2".to_string(), profile(json!({"inherits": "loop1"}))),
            ("ok".to_string(), profile(json!({}))),
            ("badpath".to_string(), profile(json!({"compose": {"nope.x": "ok"}}))),
        ]);
        assert!(matches!(resolve_overlay(&modes, "missing", &base), Err(ModeError::Unknown(_))));
        assert!(matches!(resolve_overlay(&modes, "loop1", &base), Err(ModeError::Cycle(_))));
        assert!(matches!(resolve_overlay(&modes, "badpath", &base), Err(ModeError::Compose { .. })));
    }
}

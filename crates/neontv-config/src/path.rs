//! Dotted config paths: `grid.columns`, `channels.pinned[2].title`,
//! `hotkeys.bindings."$leader+Return".call`.
//!
//! Grammar: segments separated by `.`; a segment is a bare word (any
//! characters except `.`, `[`, `]`, `"` and whitespace) or a double-quoted
//! string with `\"` / `\\` escapes; any segment may be followed by `[n]`
//! array indices.

use serde_json::{Map, Value};
use std::fmt;
use std::str::FromStr;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Segment {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConfigPath(pub Vec<Segment>);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("invalid path {path:?}: {reason}")]
    Syntax { path: String, reason: String },
    #[error("cannot descend into {at} (not a table or array)")]
    NotContainer { at: String },
    #[error("index {index} out of bounds at {at} (length {len})")]
    OutOfBounds { at: String, index: usize, len: usize },
}

impl ConfigPath {
    pub fn root() -> Self {
        Self(Vec::new())
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn key(mut self, k: impl Into<String>) -> Self {
        self.0.push(Segment::Key(k.into()));
        self
    }

    pub fn index(mut self, i: usize) -> Self {
        self.0.push(Segment::Index(i));
        self
    }

    pub fn segments(&self) -> &[Segment] {
        &self.0
    }

    pub fn parent(&self) -> Option<ConfigPath> {
        if self.0.is_empty() { None } else { Some(ConfigPath(self.0[..self.0.len() - 1].to_vec())) }
    }

    pub fn starts_with(&self, prefix: &ConfigPath) -> bool {
        self.0.starts_with(&prefix.0)
    }

    /// First key segment, if any.
    pub fn first_key(&self) -> Option<&str> {
        match self.0.first() {
            Some(Segment::Key(k)) => Some(k),
            _ => None,
        }
    }

    pub fn join(&self, other: &ConfigPath) -> ConfigPath {
        let mut v = self.0.clone();
        v.extend(other.0.iter().cloned());
        ConfigPath(v)
    }
}

fn is_bare_char(c: char) -> bool {
    !(c == '.' || c == '[' || c == ']' || c == '"' || c.is_whitespace())
}

impl FromStr for ConfigPath {
    type Err = PathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = |reason: &str| PathError::Syntax { path: s.to_owned(), reason: reason.to_owned() };
        let mut segs = Vec::new();
        let chars: Vec<char> = s.trim().chars().collect();
        if chars.is_empty() {
            return Ok(ConfigPath::root());
        }
        let mut i = 0;
        let mut expect_segment = true;
        while i < chars.len() {
            if expect_segment {
                if chars[i] == '"' {
                    let mut key = String::new();
                    i += 1;
                    loop {
                        match chars.get(i) {
                            None => return Err(err("unterminated quote")),
                            Some('\\') => {
                                key.push(*chars.get(i + 1).ok_or_else(|| err("dangling escape"))?);
                                i += 2;
                            }
                            Some('"') => {
                                i += 1;
                                break;
                            }
                            Some(c) => {
                                key.push(*c);
                                i += 1;
                            }
                        }
                    }
                    segs.push(Segment::Key(key));
                } else {
                    let start = i;
                    while i < chars.len() && is_bare_char(chars[i]) {
                        i += 1;
                    }
                    if start == i {
                        return Err(err("empty segment"));
                    }
                    segs.push(Segment::Key(chars[start..i].iter().collect()));
                }
                expect_segment = false;
            } else {
                match chars[i] {
                    '.' => {
                        expect_segment = true;
                        i += 1;
                    }
                    '[' => {
                        let close = chars[i..].iter().position(|&c| c == ']').ok_or_else(|| err("missing ]"))?;
                        let num: String = chars[i + 1..i + close].iter().collect();
                        let idx =
                            num.trim().parse::<usize>().map_err(|_| err("index must be a non-negative integer"))?;
                        segs.push(Segment::Index(idx));
                        i += close + 1;
                    }
                    _ => return Err(err("expected '.' or '['")),
                }
            }
        }
        if expect_segment {
            return Err(err("trailing '.'"));
        }
        Ok(ConfigPath(segs))
    }
}

impl fmt::Display for ConfigPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, seg) in self.0.iter().enumerate() {
            match seg {
                Segment::Index(i) => write!(f, "[{i}]")?,
                Segment::Key(k) => {
                    if n > 0 {
                        f.write_str(".")?;
                    }
                    let plain = !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                    if plain {
                        f.write_str(k)?;
                    } else {
                        f.write_str("\"")?;
                        for c in k.chars() {
                            if c == '"' || c == '\\' {
                                f.write_str("\\")?;
                            }
                            write!(f, "{c}")?;
                        }
                        f.write_str("\"")?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl serde::Serialize for ConfigPath {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// Look up a path.
pub fn get<'a>(root: &'a Value, path: &ConfigPath) -> Option<&'a Value> {
    let mut cur = root;
    for seg in &path.0 {
        cur = match (seg, cur) {
            (Segment::Key(k), Value::Object(m)) => m.get(k)?,
            (Segment::Index(i), Value::Array(a)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Set a value, creating intermediate tables. An index may address an
/// existing element or append at `len`.
pub fn set(root: &mut Value, path: &ConfigPath, value: Value) -> Result<(), PathError> {
    if path.is_root() {
        *root = value;
        return Ok(());
    }
    let mut cur = root;
    let last = path.0.len() - 1;
    for (n, seg) in path.0.iter().enumerate() {
        let at = || ConfigPath(path.0[..n].to_vec()).to_string();
        if cur.is_null() {
            *cur = match seg {
                Segment::Key(_) => Value::Object(Map::new()),
                Segment::Index(_) => Value::Array(Vec::new()),
            };
        }
        cur = match (seg, cur) {
            (Segment::Key(k), Value::Object(m)) => {
                if n == last {
                    m.insert(k.clone(), value);
                    return Ok(());
                }
                m.entry(k.clone()).or_insert(Value::Null)
            }
            (Segment::Index(i), Value::Array(a)) => {
                let len = a.len();
                if *i > len {
                    return Err(PathError::OutOfBounds { at: at(), index: *i, len });
                }
                if *i == len {
                    a.push(Value::Null);
                }
                if n == last {
                    a[*i] = value;
                    return Ok(());
                }
                &mut a[*i]
            }
            _ => return Err(PathError::NotContainer { at: at() }),
        };
    }
    unreachable!("loop returns on the last segment")
}

/// Remove a value and prune tables left empty by the removal.
pub fn remove(root: &mut Value, path: &ConfigPath) -> Option<Value> {
    fn go(cur: &mut Value, segs: &[Segment]) -> Option<Value> {
        let (first, rest) = segs.split_first()?;
        if rest.is_empty() {
            return match (first, cur) {
                (Segment::Key(k), Value::Object(m)) => m.shift_remove(k),
                (Segment::Index(i), Value::Array(a)) if *i < a.len() => Some(a.remove(*i)),
                _ => None,
            };
        }
        let (removed, now_empty, key) = match (first, &mut *cur) {
            (Segment::Key(k), Value::Object(m)) => {
                let child = m.get_mut(k)?;
                let r = go(child, rest);
                (r, matches!(child, Value::Object(c) if c.is_empty()), Some(k.clone()))
            }
            (Segment::Index(i), Value::Array(a)) => (go(a.get_mut(*i)?, rest), false, None),
            _ => return None,
        };
        if now_empty && let (Some(k), Value::Object(m)) = (key, cur) {
            m.shift_remove(&k);
        }
        removed
    }
    if path.is_root() {
        return Some(std::mem::replace(root, Value::Object(Map::new())));
    }
    go(root, &path.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(s: &str) -> ConfigPath {
        s.parse().unwrap()
    }

    #[test]
    fn parse_and_display() {
        assert_eq!(p("grid.columns").0, vec![Segment::Key("grid".into()), Segment::Key("columns".into())]);
        assert_eq!(p("channels.pinned[2].title").to_string(), "channels.pinned[2].title");
        let q = p(r#"hotkeys.bindings."$leader+Return".call"#);
        assert_eq!(q.0[2], Segment::Key("$leader+Return".into()));
        assert_eq!(q.to_string(), r#"hotkeys.bindings."$leader+Return".call"#);
        // Bare segments may contain $ and + for CLI convenience.
        assert_eq!(p("hotkeys.bindings.$leader+Return.call"), q);
        assert_eq!(p(r#"a."x\"y".b"#).0[1], Segment::Key("x\"y".into()));
        assert!(p("").is_root());
        for bad in ["a.", ".a", "a..b", "a[x]", "a[1", "\"open", "a b"] {
            assert!(bad.parse::<ConfigPath>().is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn get_set_remove() {
        let mut v = json!({"grid": {"columns": 4}, "list": [1, 2]});
        assert_eq!(get(&v, &p("grid.columns")), Some(&json!(4)));
        set(&mut v, &p("grid.rows"), json!(3)).unwrap();
        set(&mut v, &p("new.deep.key"), json!(true)).unwrap();
        set(&mut v, &p("list[2]"), json!(3)).unwrap();
        assert!(set(&mut v, &p("list[9]"), json!(0)).is_err());
        assert!(set(&mut v, &p("grid.columns.x"), json!(0)).is_err());
        assert_eq!(v["grid"]["rows"], 3);
        assert_eq!(v["new"]["deep"]["key"], true);
        assert_eq!(v["list"], json!([1, 2, 3]));
        assert_eq!(remove(&mut v, &p("new.deep.key")), Some(json!(true)));
        assert!(v.get("new").is_none(), "empty parents are pruned");
        assert_eq!(remove(&mut v, &p("missing.key")), None);
    }
}

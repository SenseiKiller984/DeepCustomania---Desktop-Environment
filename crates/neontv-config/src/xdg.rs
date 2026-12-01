//! XDG base-directory lookup and `~` / `$VAR` expansion.

use std::env;
use std::path::PathBuf;

fn env_path(var: &str) -> Option<PathBuf> {
    env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute())
}

pub fn home() -> PathBuf {
    env_path("HOME").unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_home() -> PathBuf {
    env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
}

pub fn data_home() -> PathBuf {
    env_path("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"))
}

pub fn state_home() -> PathBuf {
    env_path("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state"))
}

pub fn cache_home() -> PathBuf {
    env_path("XDG_CACHE_HOME").unwrap_or_else(|| home().join(".cache"))
}

fn split_dirs(var: &str, default: &str) -> Vec<PathBuf> {
    let raw = env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_owned());
    raw.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute()).collect()
}

/// `$XDG_CONFIG_DIRS`, most important first.
pub fn config_dirs() -> Vec<PathBuf> {
    split_dirs("XDG_CONFIG_DIRS", "/etc/xdg")
}

/// `$XDG_DATA_DIRS`, most important first.
pub fn data_dirs() -> Vec<PathBuf> {
    split_dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
}

/// `$XDG_RUNTIME_DIR`, if set.
pub fn runtime_dir() -> Option<PathBuf> {
    env_path("XDG_RUNTIME_DIR")
}

fn lookup(var: &str) -> Option<String> {
    let fallback = match var {
        "HOME" => Some(home()),
        "XDG_CONFIG_HOME" => Some(config_home()),
        "XDG_DATA_HOME" => Some(data_home()),
        "XDG_STATE_HOME" => Some(state_home()),
        "XDG_CACHE_HOME" => Some(cache_home()),
        "XDG_RUNTIME_DIR" => runtime_dir(),
        _ => None,
    };
    match fallback {
        Some(p) => Some(p.to_string_lossy().into_owned()),
        None => env::var(var).ok(),
    }
}

/// Expand a leading `~` and `$VAR` / `${VAR}` references. XDG variables fall
/// back to their spec defaults when unset; other unset variables expand to
/// an empty string.
pub fn expand(input: &str) -> PathBuf {
    let mut s = String::with_capacity(input.len());
    let rest = if input == "~" || input.starts_with("~/") {
        s.push_str(&home().to_string_lossy());
        &input[1..]
    } else {
        input
    };
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let (name, consumed) = if bytes.get(i + 1) == Some(&b'{') {
                match rest[i + 2..].find('}') {
                    Some(end) => (&rest[i + 2..i + 2 + end], end + 3),
                    None => ("", 0),
                }
            } else {
                let len = rest[i + 1..].bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
                (&rest[i + 1..i + 1 + len], len + 1)
            };
            if !name.is_empty() {
                s.push_str(&lookup(name).unwrap_or_default());
                i += consumed;
                continue;
            }
        }
        let ch = rest[i..].chars().next().expect("in bounds");
        s.push(ch);
        i += ch.len_utf8();
    }
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion() {
        let home = home();
        assert_eq!(expand("~"), home);
        assert_eq!(expand("~/x"), home.join("x"));
        assert_eq!(expand("/a/${HOME}/b"), PathBuf::from(format!("/a/{}/b", home.display())));
        assert_eq!(expand("$XDG_CONFIG_HOME/neontv"), config_home().join("neontv"));
        assert_eq!(expand("/no/vars"), PathBuf::from("/no/vars"));
        assert_eq!(expand("cost$"), PathBuf::from("cost$"));
        assert_eq!(expand("ünïcode/~"), PathBuf::from("ünïcode/~"));
    }
}

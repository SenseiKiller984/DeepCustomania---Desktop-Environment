//! Glob matching over dot-separated names (topics and config paths).
//!
//! * `*` matches any run of characters inside one segment,
//! * `?` matches one character inside one segment,
//! * `**` as a whole segment matches zero or more segments.
//!
//! Segments are separated by `.`; a double-quoted segment (`"a.b"`) may
//! contain dots, so config paths such as `hotkeys.bindings."Super+.".action`
//! split correctly.

/// Split a dotted name into segments, honouring double-quoted segments.
/// Quotes are kept so that a quoted pattern segment only matches a quoted
/// subject segment with the same content.
pub fn split_segments(name: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = name.as_bytes();
    let mut start = 0;
    let mut in_quotes = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_quotes => i += 1,
            b'"' => in_quotes = !in_quotes,
            b'.' if !in_quotes => {
                out.push(&name[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&name[start..]);
    out
}

/// Match one segment against a segment pattern containing `*` / `?`.
fn segment_match(pat: &[u8], text: &[u8]) -> bool {
    // Iterative wildcard match with backtracking on the last `*`.
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while t < text.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

fn segments_match(pat: &[&str], text: &[&str]) -> bool {
    match pat.split_first() {
        None => text.is_empty(),
        Some((&"**", rest)) => (0..=text.len()).any(|skip| segments_match(rest, &text[skip..])),
        Some((first, rest)) => match text.split_first() {
            Some((t, trest)) => segment_match(first.as_bytes(), t.as_bytes()) && segments_match(rest, trest),
            None => false,
        },
    }
}

/// True if `text` can be extended (by appending segments) to match `pat`.
fn prefix_compatible(pat: &[&str], text: &[&str]) -> bool {
    match (pat.split_first(), text.split_first()) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some((&"**", _)), Some(_)) => true,
        (Some((p, prest)), Some((t, trest))) => {
            segment_match(p.as_bytes(), t.as_bytes()) && prefix_compatible(prest, trest)
        }
    }
}

/// Exact glob match of a whole name.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    segments_match(&split_segments(pattern), &split_segments(text))
}

/// Topic filter: the pattern matches the topic itself or any of its ancestors,
/// so `pkg` receives `pkg.job.progress` and `pkg.*` receives it too.
pub fn topic_match(pattern: &str, topic: &str) -> bool {
    let pat = split_segments(pattern);
    let text = split_segments(topic);
    (1..=text.len()).any(|n| segments_match(&pat, &text[..n]))
}

/// Config-path filter: like [`topic_match`], plus a change reported at an
/// ancestor of the pattern also matches (a whole subtree replaced at
/// `theme.overrides` is relevant to a subscriber of `theme.overrides.accent`).
pub fn path_match(pattern: &str, path: &str) -> bool {
    let pat = split_segments(pattern);
    let text = split_segments(path);
    (1..=text.len()).any(|n| segments_match(&pat, &text[..n])) || prefix_compatible(&pat, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments() {
        assert_eq!(split_segments("a.b.c"), ["a", "b", "c"]);
        assert_eq!(
            split_segments(r#"hotkeys.bindings."Super+.".action"#),
            ["hotkeys", "bindings", "\"Super+.\"", "action"]
        );
    }

    #[test]
    fn globbing() {
        assert!(glob_match("config.changed", "config.changed"));
        assert!(glob_match("config.*", "config.changed"));
        assert!(!glob_match("config.*", "config.changed.more"));
        assert!(glob_match("config.**", "config.changed.more"));
        assert!(glob_match("**", "anything.at.all"));
        assert!(glob_match("pkg.job.*ed", "pkg.job.started"));
        assert!(glob_match("pkg.jo?.log", "pkg.job.log"));
        assert!(!glob_match("pkg.*", "config.changed"));
        assert!(glob_match("**.progress", "pkg.job.progress"));
    }

    #[test]
    fn topics() {
        assert!(topic_match("pkg", "pkg.job.progress"));
        assert!(topic_match("pkg.job", "pkg.job.log"));
        assert!(topic_match("*", "mode.changed"));
        assert!(!topic_match("pkg.job.log", "pkg.job"));
    }

    #[test]
    fn paths() {
        assert!(path_match("theme", "theme.overrides.accent"));
        assert!(path_match("theme.*", "theme.overrides.accent"));
        assert!(path_match("theme.overrides.accent", "theme.overrides"));
        assert!(path_match("grid.*", "grid"));
        assert!(!path_match("grid.columns", "grid.rows"));
        assert!(!path_match("audio", "grid.rows"));
    }
}

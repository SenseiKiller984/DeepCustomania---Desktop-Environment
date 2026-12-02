//! The Bare Bones console: a TTY-style overlay that shows raw bus traffic
//! (events and calls) and runs IPC methods typed at its prompt.

use serde_json::Value;
use std::collections::VecDeque;

/// Lines kept in the scrollback.
const SCROLLBACK: usize = 256;
/// Longest line kept (characters).
const MAX_LINE: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// An event seen on the bus.
    Event,
    /// A call made to the compositor.
    Call,
    /// A command typed at the prompt.
    Input,
    /// A successful result.
    Result,
    /// An error.
    Error,
}

impl LineKind {
    pub fn marker(self) -> &'static str {
        match self {
            Self::Event => "<",
            Self::Call => ">",
            Self::Input => "$",
            Self::Result => "=",
            Self::Error => "!",
        }
    }
}

/// A key typed while the console has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleKey {
    Char(char),
    Backspace,
    Submit,
    Clear,
}

#[derive(Debug, Default)]
pub struct Console {
    lines: VecDeque<(LineKind, String)>,
    pub input: String,
    /// Bumped on every change, so the renderer knows to redraw.
    pub revision: u64,
}

impl Console {
    pub fn push(&mut self, kind: LineKind, text: impl AsRef<str>) {
        for line in text.as_ref().lines() {
            let mut l: String = line.chars().take(MAX_LINE).collect();
            if line.chars().count() > MAX_LINE {
                l.push('…');
            }
            self.lines.push_back((kind, l));
        }
        while self.lines.len() > SCROLLBACK {
            self.lines.pop_front();
        }
        self.revision += 1;
    }

    /// Record a bus event.
    pub fn event(&mut self, topic: &str, data: &Value) {
        self.push(LineKind::Event, format!("{topic} {}", compact(data)));
    }

    /// Record a call made to us.
    pub fn call(&mut self, method: &str, params: &Value) {
        self.push(LineKind::Call, format!("{method} {}", compact(params)));
    }

    /// The last `n` lines, oldest first.
    pub fn tail(&self, n: usize) -> impl Iterator<Item = &(LineKind, String)> {
        self.lines.iter().skip(self.lines.len().saturating_sub(n))
    }

    /// Apply a key; returns a command line when one was submitted.
    pub fn key(&mut self, key: ConsoleKey) -> Option<String> {
        self.revision += 1;
        match key {
            ConsoleKey::Char(c) => self.input.push(c),
            ConsoleKey::Backspace => {
                self.input.pop();
            }
            ConsoleKey::Clear => self.input.clear(),
            ConsoleKey::Submit => {
                let line = std::mem::take(&mut self.input);
                let line = line.trim();
                if !line.is_empty() {
                    self.push(LineKind::Input, line);
                    return Some(line.to_owned());
                }
            }
        }
        None
    }
}

/// One-line JSON, `null` shown as nothing.
pub fn compact(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Parse `namespace.method [json-params]`.
pub fn parse_command(line: &str) -> Result<(String, Value), String> {
    let line = line.trim();
    let (method, rest) = match line.split_once(char::is_whitespace) {
        Some((m, r)) => (m, r.trim()),
        None => (line, ""),
    };
    if method.is_empty() || !method.contains('.') {
        return Err(format!("expected `namespace.method [json]`, got {line:?}"));
    }
    let params = if rest.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(rest).map_err(|e| format!("params are not JSON: {e}"))?
    };
    Ok((method.to_owned(), params))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commands() {
        assert_eq!(parse_command("grid.home").unwrap(), ("grid.home".into(), Value::Null));
        assert_eq!(parse_command(" grid.page  {\"page\": 1} ").unwrap(), ("grid.page".into(), json!({"page": 1})));
        assert!(parse_command("hello").is_err());
        assert!(parse_command("grid.page {oops").is_err());
    }

    #[test]
    fn scrollback_and_input() {
        let mut c = Console::default();
        for i in 0..300 {
            c.push(LineKind::Event, format!("e{i}"));
        }
        assert_eq!(c.tail(2).map(|l| l.1.as_str()).collect::<Vec<_>>(), ["e298", "e299"]);
        assert_eq!(c.tail(1000).count(), SCROLLBACK);
        for ch in "grid.homex".chars() {
            assert_eq!(c.key(ConsoleKey::Char(ch)), None);
        }
        c.key(ConsoleKey::Backspace);
        assert_eq!(c.key(ConsoleKey::Submit).as_deref(), Some("grid.home"));
        assert!(c.input.is_empty());
        assert_eq!(c.tail(1).next().unwrap().0, LineKind::Input);
        assert_eq!(c.key(ConsoleKey::Submit), None);
        c.event("config.changed", &json!({"a": 1}));
        assert_eq!(c.tail(1).next().unwrap().1, "config.changed {\"a\":1}");
        c.push(LineKind::Result, "x".repeat(500));
        assert_eq!(c.tail(1).next().unwrap().1.chars().count(), MAX_LINE + 1);
    }
}

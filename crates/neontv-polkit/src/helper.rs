//! The PAM conversation through polkit's setuid `polkit-agent-helper-1`.
//!
//! The helper is started with the user name, reads the request's cookie
//! from its first input line, then runs PAM: it prints
//! `PAM_PROMPT_ECHO_OFF <text>` / `PAM_PROMPT_ECHO_ON <text>` when it needs
//! an answer (one line back), `PAM_ERROR_MSG` / `PAM_TEXT_INFO` messages,
//! and finally `SUCCESS` or `FAILURE`. On success the helper itself tells
//! polkitd, so the agent only relays.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};

/// What the helper said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperEvent {
    Prompt {
        text: String,
        echo: bool,
    },
    Info(String),
    Error(String),
    Success,
    Failure,
    /// The helper ended without saying how it went.
    Exited,
}

/// Parse one line of helper output.
pub fn parse_line(line: &str) -> Option<HelperEvent> {
    let line = line.trim_end_matches(['\n', '\r']);
    let rest = |p: &str| line.strip_prefix(p).map(|r| r.trim().to_owned());
    if let Some(t) = rest("PAM_PROMPT_ECHO_OFF") {
        Some(HelperEvent::Prompt { text: t, echo: false })
    } else if let Some(t) = rest("PAM_PROMPT_ECHO_ON") {
        Some(HelperEvent::Prompt { text: t, echo: true })
    } else if let Some(t) = rest("PAM_ERROR_MSG") {
        Some(HelperEvent::Error(t))
    } else if let Some(t) = rest("PAM_TEXT_INFO") {
        Some(HelperEvent::Info(t))
    } else if line == "SUCCESS" {
        Some(HelperEvent::Success)
    } else if line == "FAILURE" {
        Some(HelperEvent::Failure)
    } else {
        None
    }
}

/// Where polkit installs the helper (`$NEONTV_POLKIT_HELPER` overrides).
pub fn helper_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("NEONTV_POLKIT_HELPER") {
        return Some(PathBuf::from(p));
    }
    [
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-agent-helper-1",
        "/usr/lib/policykit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-1/polkit-agent-helper-1",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

/// A running helper. Dropping it ends the conversation.
#[derive(Debug)]
pub struct Helper {
    child: Child,
    stdin: ChildStdin,
}

impl Helper {
    /// Start authenticating `user` for `cookie`; every line the helper
    /// prints goes to `on_event` (from a reader thread), then `Exited`.
    pub fn start(
        path: &std::path::Path,
        user: &str,
        cookie: &str,
        on_event: impl Fn(HelperEvent) + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut child =
            Command::new(path).arg(user).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        writeln!(stdin, "{cookie}")?;
        stdin.flush()?;
        std::thread::Builder::new().name("polkit-helper".into()).spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                match parse_line(&line) {
                    Some(ev) => on_event(ev),
                    None if !line.trim().is_empty() => tracing::debug!("helper: {line}"),
                    None => {}
                }
            }
            on_event(HelperEvent::Exited);
        })?;
        Ok(Self { child, stdin })
    }

    /// Answer the current prompt.
    pub fn answer(&mut self, text: &str) -> std::io::Result<()> {
        if text.contains(['\n', '\r']) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "answers are one line"));
        }
        writeln!(self.stdin, "{text}")?;
        self.stdin.flush()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(
            parse_line("PAM_PROMPT_ECHO_OFF Password: \n"),
            Some(HelperEvent::Prompt { text: "Password:".into(), echo: false })
        );
        assert_eq!(
            parse_line("PAM_PROMPT_ECHO_ON login:"),
            Some(HelperEvent::Prompt { text: "login:".into(), echo: true })
        );
        assert_eq!(parse_line("PAM_ERROR_MSG Sorry"), Some(HelperEvent::Error("Sorry".into())));
        assert_eq!(parse_line("PAM_TEXT_INFO Touch the key"), Some(HelperEvent::Info("Touch the key".into())));
        assert_eq!(parse_line("SUCCESS"), Some(HelperEvent::Success));
        assert_eq!(parse_line("FAILURE\n"), Some(HelperEvent::Failure));
        assert_eq!(parse_line("noise"), None);
    }

    #[test]
    fn conversation_with_a_fake_helper() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("helper");
        std::fs::write(
            &script,
            "#!/bin/sh\nread cookie\n[ \"$cookie\" = c00kie ] || { echo FAILURE; exit 1; }\necho \"PAM_PROMPT_ECHO_OFF Password: \"\nread pw\nif [ \"$pw\" = \"$1-pw\" ]; then echo SUCCESS; else echo 'PAM_ERROR_MSG wrong'; echo FAILURE; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

        let run = |answer: &str| {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut h = Helper::start(&script, "alice", "c00kie", move |e| {
                let _ = tx.send(e);
            })
            .unwrap();
            assert_eq!(rx.recv().unwrap(), HelperEvent::Prompt { text: "Password:".into(), echo: false });
            h.answer(answer).unwrap();
            let mut seen = Vec::new();
            loop {
                let e = rx.recv().unwrap();
                if e == HelperEvent::Exited {
                    break seen;
                }
                seen.push(e);
            }
        };
        assert_eq!(run("alice-pw"), [HelperEvent::Success]);
        assert_eq!(run("nope"), [HelperEvent::Error("wrong".into()), HelperEvent::Failure]);
    }
}

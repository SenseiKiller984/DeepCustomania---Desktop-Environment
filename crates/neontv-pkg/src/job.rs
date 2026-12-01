//! Executing a [`Plan`] while streaming its output and progress.

use crate::progress::{Progress, ProgressParser, Stage};
use crate::{Plan, strip_ansi};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobEvent {
    Started { pid: u32, argv: Vec<String> },
    Log { stream: Stream, line: String },
    Progress(Progress),
    Finished(JobOutcome),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOutcome {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Read a pipe, splitting on `\n` and `\r` (progress bars redraw with `\r`).
fn pump(mut r: impl Read, stream: Stream, tx: mpsc::Sender<(Stream, String)>) {
    let mut buf = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\n' || b == b'\r' {
                        if !pending.is_empty() {
                            let line = String::from_utf8_lossy(&pending).into_owned();
                            pending.clear();
                            if tx.send((stream, line)).is_err() {
                                return;
                            }
                        }
                    } else {
                        pending.push(b);
                    }
                }
            }
        }
    }
    if !pending.is_empty() {
        let _ = tx.send((stream, String::from_utf8_lossy(&pending).into_owned()));
    }
}

fn signal_group(pid: u32, sig: i32) {
    // The child leads its own process group, so this reaches helpers and
    // makepkg too. Processes that became root via the elevate command
    // cannot be signalled by us; that part runs to completion.
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: kill(2) has no memory-safety preconditions.
        unsafe {
            libc::kill(-pid, sig);
        }
    }
}

/// Run `plan` to completion. `cancel` may be set from another thread.
pub fn run(
    plan: &Plan,
    mut parser: Box<dyn ProgressParser>,
    cancel: &AtomicBool,
    mut emit: impl FnMut(JobEvent),
) -> JobOutcome {
    let finish = |emit: &mut dyn FnMut(JobEvent), outcome: JobOutcome| {
        let mut p = Progress::new(
            if outcome.success { Stage::Done } else { Stage::Failed },
            match (&outcome.error, outcome.cancelled) {
                (_, true) => "Cancelled".to_owned(),
                (Some(e), _) => e.clone(),
                (None, _) if outcome.success => "Done".to_owned(),
                (None, _) => format!("Failed (exit code {})", outcome.exit_code.unwrap_or(-1)),
            },
        );
        if outcome.success {
            p.percent = Some(100.0);
        }
        emit(JobEvent::Progress(p));
        emit(JobEvent::Finished(outcome.clone()));
        outcome
    };

    let Some((prog, args)) = plan.argv.split_first() else {
        return finish(
            &mut emit,
            JobOutcome { success: false, exit_code: None, cancelled: false, error: Some("empty command".into()) },
        );
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .envs(plan.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return finish(
                &mut emit,
                JobOutcome {
                    success: false,
                    exit_code: None,
                    cancelled: false,
                    error: Some(format!("cannot start {prog}: {e}")),
                },
            );
        }
    };
    let pid = child.id();
    emit(JobEvent::Started { pid, argv: plan.argv.clone() });

    let (tx, rx) = mpsc::channel();
    let out = child.stdout.take().expect("piped");
    let err = child.stderr.take().expect("piped");
    let tx2 = tx.clone();
    let readers = [
        std::thread::spawn(move || pump(out, Stream::Stdout, tx)),
        std::thread::spawn(move || pump(err, Stream::Stderr, tx2)),
    ];

    let mut cancelled_at: Option<Instant> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((stream, raw)) => {
                let line = strip_ansi(&raw);
                if let Some(p) = parser.feed(&line) {
                    emit(JobEvent::Progress(p));
                }
                emit(JobEvent::Log { stream, line });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if cancel.load(Ordering::Relaxed) {
            match cancelled_at {
                None => {
                    signal_group(pid, libc::SIGTERM);
                    cancelled_at = Some(Instant::now());
                }
                Some(t) if t.elapsed() > Duration::from_secs(5) => signal_group(pid, libc::SIGKILL),
                Some(_) => {}
            }
        }
    }
    for r in readers {
        let _ = r.join();
    }
    let status = child.wait();
    let cancelled = cancelled_at.is_some();
    let outcome = match status {
        Ok(s) => JobOutcome { success: s.success() && !cancelled, exit_code: s.code(), cancelled, error: None },
        Err(e) => JobOutcome { success: false, exit_code: None, cancelled, error: Some(e.to_string()) },
    };
    finish(&mut emit, outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Operation;
    use crate::progress::PacmanParser;

    fn sh(script: &str) -> Plan {
        Plan {
            backend: "test".into(),
            operation: Operation::Install(vec![]),
            argv: vec!["sh".into(), "-c".into(), script.into()],
            env: vec![],
            elevated: false,
        }
    }

    #[test]
    fn streams_and_parses() {
        let mut events = Vec::new();
        let plan = sh("echo 'resolving dependencies...'; printf 'installing foo...\\r'; echo oops >&2; exit 0");
        let out = run(&plan, Box::new(PacmanParser::new()), &AtomicBool::new(false), |e| events.push(e));
        assert!(out.success);
        let logs: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                JobEvent::Log { line, .. } => Some(line.clone()),
                _ => None,
            })
            .collect();
        assert!(logs.contains(&"installing foo...".to_string()));
        assert!(logs.contains(&"oops".to_string()));
        assert!(events.iter().any(|e| matches!(e, JobEvent::Progress(p) if p.stage == Stage::Installing)));
        assert!(matches!(events.last(), Some(JobEvent::Finished(o)) if o.success));
    }

    #[test]
    fn failure_and_spawn_errors() {
        let out = run(&sh("exit 3"), Box::new(PacmanParser::new()), &AtomicBool::new(false), |_| {});
        assert_eq!((out.success, out.exit_code), (false, Some(3)));
        let bad = Plan { argv: vec!["/nonexistent/tool".into()], ..sh("") };
        let out = run(&bad, Box::new(PacmanParser::new()), &AtomicBool::new(false), |_| {});
        assert!(out.error.unwrap().contains("cannot start"));
    }

    #[test]
    fn cancellation() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c2.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let out = run(&sh("sleep 30 & wait"), Box::new(PacmanParser::new()), &cancel, |_| {});
        t.join().unwrap();
        assert!(out.cancelled && !out.success);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

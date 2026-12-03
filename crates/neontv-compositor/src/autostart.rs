//! `session.autostart`: programs started with the session (after their
//! delay) and supervised according to their restart policy. Nothing starts
//! until the configuration from neontvd has arrived (or, without neontvd,
//! after a short grace period), so the local defaults never start programs
//! the user's configuration does not list. Entries added later start right
//! away; removed entries are stopped, and so is everything when the
//! compositor exits.

use crate::state::Neon;
use neontv_config::schema::{Autostart as Spec, Restart};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use std::collections::VecDeque;
use std::process::Child;
use std::time::{Duration, Instant};

/// More than this many starts within `WINDOW` means the program keeps
/// crashing: stop restarting it.
const MAX_STARTS: usize = 5;
const WINDOW: Duration = Duration::from_secs(60);
const BACKOFF: Duration = Duration::from_secs(1);

#[derive(Debug)]
struct Entry {
    spec: Spec,
    child: Option<Child>,
    due: Option<Instant>,
    starts: VecDeque<Instant>,
    /// How it last ended (exit code; `None` for a signal), and why it could
    /// not start.
    last_exit: Option<Option<i32>>,
    error: Option<String>,
}

/// How long to wait for neontvd's configuration before using the local one.
const GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub struct Supervisor {
    entries: Vec<Entry>,
    armed: bool,
}

/// Ask a child to stop (SIGTERM) and reap it in the background.
fn stop(mut child: Child) {
    if matches!(child.try_wait(), Ok(None)) {
        // SAFETY: plain kill(2) on a pid we spawned and have not reaped.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        for e in &mut self.entries {
            if let Some(c) = e.child.take() {
                stop(c);
            }
        }
    }
}

impl Supervisor {
    /// Follow the configured list: keep matching entries, add new ones due
    /// after their delay.
    pub fn reconcile(&mut self, specs: &[Spec]) {
        let now = Instant::now();
        let mut old = std::mem::take(&mut self.entries);
        for spec in specs {
            if spec.cmd.is_empty() {
                continue;
            }
            match old.iter().position(|e| e.spec.cmd == spec.cmd && e.spec.name == spec.name) {
                Some(i) => {
                    let mut e = old.swap_remove(i);
                    e.spec = spec.clone();
                    self.entries.push(e);
                }
                None => self.entries.push(Entry {
                    spec: spec.clone(),
                    child: None,
                    due: Some(now + Duration::from_millis(u64::from(spec.delay_ms))),
                    starts: VecDeque::new(),
                    last_exit: None,
                    error: None,
                }),
            }
        }
        for mut e in old {
            tracing::info!("autostart {:?} removed from the configuration; stopping it", e.spec.name);
            if let Some(c) = e.child.take() {
                stop(c);
            }
        }
    }

    /// Start counting delays: the real configuration is in.
    pub fn arm(&mut self) {
        if self.armed {
            return;
        }
        self.armed = true;
        let now = Instant::now();
        for e in &mut self.entries {
            if e.due.is_some() {
                e.due = Some(now + Duration::from_millis(u64::from(e.spec.delay_ms)));
            }
        }
    }

    /// How start-up went, for NeonBoot: `None` while something is still due
    /// or started less than `settle` ago; else the problems (empty: all
    /// fine) and the names of what runs.
    pub fn health(&mut self, settle: Duration) -> Option<(Vec<String>, Vec<String>)> {
        if !self.armed {
            return None;
        }
        let now = Instant::now();
        let mut problems = Vec::new();
        let mut running = Vec::new();
        for e in &mut self.entries {
            let name = if e.spec.name.is_empty() { e.spec.cmd.join(" ") } else { e.spec.name.clone() };
            if e.due.is_some() || e.starts.back().is_some_and(|t| now.duration_since(*t) < settle) {
                return None;
            }
            let alive = e.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)));
            if alive {
                running.push(name);
            } else if let Some(err) = &e.error {
                problems.push(format!("{name} could not start ({err})"));
            } else if e.starts.len() >= MAX_STARTS {
                problems.push(format!("{name} keeps stopping"));
            } else {
                match e.last_exit {
                    Some(Some(0)) | None => {}
                    Some(Some(code)) => problems.push(format!("{name} stopped (exit {code})")),
                    Some(None) => problems.push(format!("{name} was killed")),
                }
            }
        }
        Some((problems, running))
    }

    /// Entries as JSON (for `session.autostart`).
    pub fn to_json(&mut self) -> serde_json::Value {
        let list: Vec<_> = self
            .entries
            .iter_mut()
            .map(|e| {
                let running = e.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)));
                serde_json::json!({
                    "name": e.spec.name, "cmd": e.spec.cmd, "restart": e.spec.restart,
                    "running": running, "pid": e.child.as_ref().filter(|_| running).map(Child::id),
                    "starts": e.starts.len(), "pending": e.due.is_some(),
                })
            })
            .collect();
        serde_json::Value::Array(list)
    }
}

/// Start supervising.
pub fn start(handle: &LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    handle
        .insert_source(Timer::immediate(), |_, _, neon: &mut Neon| {
            neon.tick_autostart();
            TimeoutAction::ToDuration(Duration::from_millis(250))
        })
        .map_err(|e| anyhow::anyhow!("cannot start the autostart supervisor: {e}"))?;
    Ok(())
}

impl Neon {
    /// `session.autostart`, and the input method (`input.ime`).
    pub fn autostart_specs(&self) -> Vec<Spec> {
        let mut specs = self.cfg.session.autostart.clone();
        specs.extend(self.cfg.input.ime.autostart());
        specs
    }

    pub fn tick_autostart(&mut self) {
        if !self.autostart.armed {
            if self.ipc.socket_path().is_none() || self.start.elapsed() >= GRACE {
                self.autostart.arm();
            } else {
                return;
            }
        }
        let now = Instant::now();
        let mut to_start = Vec::new();
        for (i, e) in self.autostart.entries.iter_mut().enumerate() {
            if let Some(child) = &mut e.child
                && let Ok(Some(status)) = child.try_wait()
            {
                e.child = None;
                e.last_exit = Some(status.code());
                let again = match e.spec.restart {
                    Restart::Always => true,
                    Restart::OnFailure => !status.success(),
                    Restart::Never => false,
                };
                tracing::info!(
                    "autostart {:?} exited ({status}){}",
                    e.spec.name,
                    if again { "; restarting" } else { "" }
                );
                if again {
                    while e.starts.front().is_some_and(|t| now.duration_since(*t) > WINDOW) {
                        e.starts.pop_front();
                    }
                    if e.starts.len() >= MAX_STARTS {
                        tracing::warn!("autostart {:?} keeps exiting; giving up", e.spec.name);
                    } else {
                        e.due = Some(now + BACKOFF);
                    }
                }
            }
            if e.due.is_some_and(|d| now >= d) {
                e.due = None;
                to_start.push(i);
            }
        }
        for i in to_start {
            let argv = self.autostart.entries[i].spec.cmd.clone();
            match self.spawn_child(&argv, true) {
                Ok(child) => {
                    tracing::info!(pid = child.id(), ?argv, "autostarted");
                    let e = &mut self.autostart.entries[i];
                    e.starts.push_back(now);
                    e.child = Some(child);
                    e.error = None;
                }
                Err(err) => {
                    tracing::warn!("autostart {argv:?}: {err}");
                    self.autostart.entries[i].error = Some(err.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, cmd: &[&str], delay_ms: u32) -> Spec {
        Spec {
            name: name.into(),
            cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
            delay_ms,
            restart: Restart::Never,
        }
    }

    #[test]
    fn reconcile_keeps_adds_and_drops() {
        let mut s = Supervisor::default();
        s.reconcile(&[spec("a", &["true"], 0), spec("b", &["false"], 5000), spec("empty", &[], 0)]);
        assert_eq!(s.entries.len(), 2);
        assert!(s.entries[1].due.unwrap() > Instant::now() + Duration::from_secs(4));
        s.entries[0].due = None;
        s.reconcile(&[spec("a", &["true"], 0), spec("c", &["sleep", "1"], 0)]);
        let names: Vec<&str> = s.entries.iter().map(|e| e.spec.name.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
        assert!(s.entries[0].due.is_none(), "kept entries are not restarted");
        let j = s.to_json();
        assert_eq!(j[1]["pending"], true);
        s.arm();
        assert!(s.armed);
    }
}

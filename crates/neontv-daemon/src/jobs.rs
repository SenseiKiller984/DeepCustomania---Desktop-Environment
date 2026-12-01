//! The package job queue. Jobs run one at a time because every system
//! package manager holds a global lock.

use crate::hub::now_ms;
use neontv_pkg::job::JobOutcome;
use neontv_pkg::{Plan, Progress, ProgressParser};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Finished jobs kept for `pkg.jobs`.
const KEEP_FINISHED: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

struct JobRec {
    plan: Plan,
    state: JobState,
    progress: Option<Progress>,
    log: VecDeque<String>,
    cancel: Arc<AtomicBool>,
    parser: Option<Box<dyn ProgressParser>>,
    created_ms: u64,
    started_ms: Option<u64>,
    finished_ms: Option<u64>,
    pid: Option<u32>,
    outcome: Option<JobOutcome>,
}

/// A job ready to run: id, plan, its progress parser and cancel flag.
pub type Startable = (u64, Plan, Box<dyn ProgressParser>, Arc<AtomicBool>);

#[derive(Default)]
pub struct Jobs {
    next: u64,
    recs: BTreeMap<u64, JobRec>,
    queue: VecDeque<u64>,
    running: Option<u64>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs").field("queue", &self.queue).field("running", &self.running).finish_non_exhaustive()
    }
}

impl Jobs {
    pub fn enqueue(&mut self, plan: Plan, parser: Box<dyn ProgressParser>) -> u64 {
        self.next += 1;
        let id = self.next;
        self.recs.insert(
            id,
            JobRec {
                plan,
                state: JobState::Queued,
                progress: None,
                log: VecDeque::new(),
                cancel: Arc::new(AtomicBool::new(false)),
                parser: Some(parser),
                created_ms: now_ms(),
                started_ms: None,
                finished_ms: None,
                pid: None,
                outcome: None,
            },
        );
        self.queue.push_back(id);
        id
    }

    /// Take the next queued job if nothing is running.
    pub fn start_next(&mut self) -> Option<Startable> {
        if self.running.is_some() {
            return None;
        }
        while let Some(id) = self.queue.pop_front() {
            let Some(rec) = self.recs.get_mut(&id) else { continue };
            if rec.state != JobState::Queued {
                continue;
            }
            rec.state = JobState::Running;
            rec.started_ms = Some(now_ms());
            self.running = Some(id);
            let parser = rec.parser.take().expect("parser present until start");
            return Some((id, rec.plan.clone(), parser, rec.cancel.clone()));
        }
        None
    }

    pub fn started(&mut self, id: u64, pid: u32) {
        if let Some(r) = self.recs.get_mut(&id) {
            r.pid = Some(pid);
        }
    }

    pub fn log(&mut self, id: u64, line: &str, keep: usize) {
        if let Some(r) = self.recs.get_mut(&id) {
            r.log.push_back(line.to_owned());
            while r.log.len() > keep.max(1) {
                r.log.pop_front();
            }
        }
    }

    pub fn progress(&mut self, id: u64, p: Progress) {
        if let Some(r) = self.recs.get_mut(&id) {
            r.progress = Some(p);
        }
    }

    pub fn finished(&mut self, id: u64, outcome: JobOutcome) {
        if let Some(r) = self.recs.get_mut(&id) {
            r.state = if outcome.cancelled {
                JobState::Cancelled
            } else if outcome.success {
                JobState::Succeeded
            } else {
                JobState::Failed
            };
            r.finished_ms = Some(now_ms());
            r.outcome = Some(outcome);
        }
        if self.running == Some(id) {
            self.running = None;
        }
        self.prune();
    }

    fn prune(&mut self) {
        let finished: Vec<u64> = self
            .recs
            .iter()
            .filter(|(_, r)| !matches!(r.state, JobState::Queued | JobState::Running))
            .map(|(id, _)| *id)
            .collect();
        if finished.len() > KEEP_FINISHED {
            for id in &finished[..finished.len() - KEEP_FINISHED] {
                self.recs.remove(id);
            }
        }
    }

    /// Cancel a job. Queued jobs are dropped (returns `Cancelled`); running
    /// jobs are signalled (returns `Running`); finished jobs return `None`.
    pub fn cancel(&mut self, id: u64) -> Option<JobState> {
        let rec = self.recs.get_mut(&id)?;
        match rec.state {
            JobState::Queued => {
                rec.state = JobState::Cancelled;
                rec.finished_ms = Some(now_ms());
                rec.outcome = Some(JobOutcome { success: false, exit_code: None, cancelled: true, error: None });
                self.queue.retain(|q| *q != id);
                Some(JobState::Cancelled)
            }
            JobState::Running => {
                rec.cancel.store(true, Ordering::Relaxed);
                Some(JobState::Running)
            }
            _ => None,
        }
    }

    pub fn running_flags(&self) -> Vec<Arc<AtomicBool>> {
        self.recs.values().filter(|r| r.state == JobState::Running).map(|r| r.cancel.clone()).collect()
    }

    fn summary_of(id: u64, r: &JobRec) -> Value {
        json!({
            "job": id,
            "backend": r.plan.backend,
            "operation": r.plan.operation,
            "argv": r.plan.argv,
            "elevated": r.plan.elevated,
            "state": r.state,
            "progress": r.progress,
            "pid": r.pid,
            "created_ms": r.created_ms,
            "started_ms": r.started_ms,
            "finished_ms": r.finished_ms,
            "outcome": r.outcome,
        })
    }

    pub fn list(&self) -> Value {
        json!(self.recs.iter().map(|(id, r)| Self::summary_of(*id, r)).collect::<Vec<_>>())
    }

    pub fn detail(&self, id: u64) -> Option<Value> {
        let r = self.recs.get(&id)?;
        let mut v = Self::summary_of(id, r);
        v["log"] = json!(r.log);
        Some(v)
    }

    pub fn summary(&self) -> Value {
        json!({"queued": self.queue.len(), "running": self.running, "known": self.recs.len()})
    }
}

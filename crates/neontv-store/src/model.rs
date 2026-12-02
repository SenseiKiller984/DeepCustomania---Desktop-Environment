//! The Store's data, independent of the UI toolkit: packages from
//! `pkg.search`/`pkg.installed`/`pkg.updates`, and package jobs followed
//! through `pkg.job.*` events.

use neontv_config::schema::CategoryRule;
use serde_json::Value;
use std::collections::BTreeMap;

/// A package as the Store shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pkg {
    pub id: String,
    pub name: String,
    pub version: String,
    pub backend: String,
    pub description: String,
    pub category: String,
    pub installed: bool,
    /// Newer version available (Updates tab).
    pub update_to: Option<String>,
    /// Extra facts for the details panel.
    pub extra: Vec<(String, String)>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned()
}

impl Pkg {
    /// From a `Package` object.
    pub fn from_package(v: &Value) -> Option<Self> {
        let id = s(v, "id");
        if id.is_empty() {
            return None;
        }
        let mut extra = Vec::new();
        for (k, label) in [("repo", "Repository"), ("maintainer", "Maintainer"), ("url", "Website")] {
            let x = s(v, k);
            if !x.is_empty() {
                extra.push((label.to_owned(), x));
            }
        }
        if let Some(votes) = v.get("votes").and_then(Value::as_u64) {
            extra.push(("Votes".into(), votes.to_string()));
        }
        if v.get("out_of_date").and_then(Value::as_bool) == Some(true) {
            extra.push(("Flagged".into(), "out of date".into()));
        }
        if let Some(iv) = v.get("installed_version").and_then(Value::as_str)
            && iv != s(v, "version")
        {
            extra.push(("Installed version".into(), iv.to_owned()));
        }
        Some(Self {
            name: s(v, "name"),
            version: s(v, "version"),
            backend: s(v, "backend"),
            description: s(v, "description"),
            category: s(v, "category"),
            installed: v.get("installed").and_then(Value::as_bool).unwrap_or(false),
            update_to: None,
            extra,
            id,
        })
    }

    /// From an `Update` object (`{id, name, from, to}`).
    pub fn from_update(v: &Value) -> Option<Self> {
        let id = s(v, "id");
        let backend = id.split_once(':').map(|(b, _)| b.to_owned())?;
        Some(Self {
            name: s(v, "name"),
            version: s(v, "from"),
            backend,
            description: format!("{} → {}", s(v, "from"), s(v, "to")),
            category: "Update".into(),
            installed: true,
            update_to: Some(s(v, "to")),
            extra: Vec::new(),
            id,
        })
    }

    /// Fold `pkg.info` details (dependencies, licences, sizes) into `extra`.
    pub fn add_info(&mut self, info: &Value) {
        let list = |k: &str| -> Option<String> {
            let a = info.get(k)?.as_array()?;
            (!a.is_empty()).then(|| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
        };
        for (k, label) in [
            ("depends", "Depends on"),
            ("optional_depends", "Optional"),
            ("make_depends", "Build needs"),
            ("licenses", "Licence"),
        ] {
            if let Some(x) = list(k) {
                self.extra.push((label.into(), x));
            }
        }
        if let Some(fields) = info.get("fields").and_then(Value::as_object) {
            for (k, v) in fields.iter().take(12) {
                if let Some(x) = v.as_str().filter(|x| !x.is_empty()) {
                    self.extra.push((k.clone(), x.to_owned()));
                }
            }
        }
    }

    /// The details text (one `Label: value` per line).
    pub fn details_text(&self) -> String {
        self.extra.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n")
    }
}

/// First letter or digit of a name, upper-cased (the card's monogram).
pub fn monogram(name: &str) -> String {
    name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

/// The search used for a category when nothing is typed: its first keyword.
pub fn category_query(rules: &[CategoryRule], category: &str) -> Option<String> {
    rules.iter().find(|r| r.name == category).and_then(|r| r.keywords.first().cloned())
}

/// A package job as the Store tracks it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Job {
    pub id: u64,
    /// Package ids (`backend:name`) the job changes; empty = everything.
    pub packages: Vec<String>,
    pub backend: String,
    pub operation: String,
    /// `queued`, `running`, `succeeded`, `failed` or `cancelled`.
    pub state: String,
    /// 0–1, or -1 before the first progress report.
    pub progress: f32,
    pub message: String,
}

impl Job {
    pub fn active(&self) -> bool {
        self.state == "queued" || self.state == "running"
    }

    pub fn title(&self) -> String {
        let what = if self.packages.is_empty() {
            format!("everything ({})", self.backend)
        } else {
            self.packages
                .iter()
                .map(|p| p.split_once(':').map_or(p.as_str(), |(_, n)| n))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let verb = match self.operation.as_str() {
            "install" => "Install",
            "remove" => "Remove",
            "upgrade" => "Update",
            other => other,
        };
        format!("{verb} {what}")
    }
}

/// Jobs by id, newest last.
#[derive(Debug, Default)]
pub struct Jobs {
    map: BTreeMap<u64, Job>,
}

/// Jobs kept after they finish (for the Activity tab).
const KEEP_FINISHED: usize = 20;

impl Jobs {
    fn from_plan(id: u64, plan: &Value, state: &str) -> Job {
        let backend = s(plan, "backend");
        let op = &plan["operation"];
        let packages = op["packages"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(|n| format!("{backend}:{n}")).collect())
            .unwrap_or_default();
        Job {
            id,
            packages,
            operation: s(op, "op"),
            backend,
            state: state.into(),
            progress: -1.0,
            message: if state == "queued" { "waiting for the previous job".into() } else { String::new() },
        }
    }

    /// Load the daemon's job list (`pkg.jobs`).
    pub fn load(&mut self, list: &Value) {
        for j in list.as_array().into_iter().flatten() {
            let Some(id) = j["job"].as_u64() else { continue };
            let mut job = Self::from_plan(id, j, &s(j, "state"));
            if let Some(p) = j["progress"]["percent"].as_f64() {
                job.progress = (p / 100.0) as f32;
            }
            job.message = s(&j["progress"], "message");
            self.map.insert(id, job);
        }
        self.trim();
    }

    /// Apply a `pkg.job.*` event; returns the job when it just finished.
    pub fn event(&mut self, topic: &str, data: &Value) -> Option<Job> {
        let id = data["job"].as_u64()?;
        match topic {
            "pkg.job.queued" => {
                self.map.insert(id, Self::from_plan(id, &data["plan"], "queued"));
            }
            "pkg.job.started" => {
                let j = self.map.entry(id).or_insert_with(|| Job { id, progress: -1.0, ..Job::default() });
                j.state = "running".into();
                j.message = "starting".into();
            }
            "pkg.job.progress" => {
                let j = self.map.get_mut(&id)?;
                if let Some(p) = data["percent"].as_f64() {
                    j.progress = (p / 100.0).clamp(0.0, 1.0) as f32;
                }
                let m = s(data, "message");
                if !m.is_empty() {
                    j.message = m;
                }
            }
            "pkg.job.finished" => {
                let j = self.map.get_mut(&id)?;
                let o = &data["outcome"];
                j.state = if o["cancelled"].as_bool() == Some(true) {
                    "cancelled"
                } else if o["success"].as_bool() == Some(true) {
                    "succeeded"
                } else {
                    "failed"
                }
                .into();
                if j.state == "succeeded" {
                    j.progress = 1.0;
                    j.message = "done".into();
                } else if let Some(e) = o["error"].as_str() {
                    j.message = e.to_owned();
                } else if let Some(c) = o["exit_code"].as_i64() {
                    j.message = format!("exit code {c}");
                } else {
                    j.message = j.state.clone();
                }
                let done = j.clone();
                self.trim();
                return Some(done);
            }
            _ => {}
        }
        None
    }

    fn trim(&mut self) {
        let finished: Vec<u64> = self.map.values().filter(|j| !j.active()).map(|j| j.id).collect();
        for id in finished.iter().take(finished.len().saturating_sub(KEEP_FINISHED)) {
            self.map.remove(id);
        }
    }

    /// The active job changing a package (an upgrade of everything on its
    /// backend counts).
    pub fn for_package(&self, id: &str) -> Option<&Job> {
        let backend = id.split_once(':').map_or("", |(b, _)| b);
        self.map.values().rev().find(|j| {
            j.active() && (j.packages.iter().any(|p| p == id) || (j.packages.is_empty() && j.backend == backend))
        })
    }

    pub fn active(&self) -> usize {
        self.map.values().filter(|j| j.active()).count()
    }

    /// Newest first.
    pub fn rows(&self) -> Vec<Job> {
        self.map.values().rev().cloned().collect()
    }
}

/// Status text for a busy package.
pub fn busy_text(job: &Job) -> String {
    let pct = if job.progress >= 0.0 { format!("{:.0}% · ", job.progress * 100.0) } else { String::new() };
    let msg = if job.message.is_empty() { job.state.clone() } else { job.message.clone() };
    format!("{pct}{msg}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn packages() {
        let p = Pkg::from_package(&json!({
            "id": "aur:retro-emu-git", "backend": "aur", "name": "retro-emu-git", "version": "2.3-1",
            "description": "Emulator", "category": "Emulators", "installed": true, "installed_version": "2.2-1",
            "votes": 12, "maintainer": "someone", "out_of_date": true
        }))
        .unwrap();
        assert_eq!(p.backend, "aur");
        assert!(p.installed);
        let text = p.details_text();
        assert!(
            text.contains("Votes: 12") && text.contains("Installed version: 2.2-1") && text.contains("out of date")
        );
        assert!(Pkg::from_package(&json!({"name": "x"})).is_none());

        let u = Pkg::from_update(&json!({"id": "pacman:linux", "name": "linux", "from": "6.1", "to": "6.2"})).unwrap();
        assert_eq!((u.backend.as_str(), u.update_to.as_deref()), ("pacman", Some("6.2")));

        let mut p = p;
        p.add_info(&json!({"depends": ["glibc", "sdl2"], "licenses": [], "fields": {"Packager": "Me"}}));
        assert!(p.details_text().contains("Depends on: glibc, sdl2"));
        assert!(!p.details_text().contains("Licence"));
        assert_eq!(monogram("0ad"), "0");
        assert_eq!(monogram("-x-ray"), "X");
        assert_eq!(monogram(""), "?");
    }

    #[test]
    fn categories() {
        let rules = neontv_config::Config::default().store.categories;
        assert_eq!(category_query(&rules, "Emulators").as_deref(), Some("emulator"));
        assert_eq!(category_query(&rules, "Nope"), None);
    }

    #[test]
    fn job_lifecycle() {
        let mut jobs = Jobs::default();
        let plan = json!({"backend": "fake", "operation": {"op": "install", "packages": ["space-blaster"]}});
        assert!(jobs.event("pkg.job.queued", &json!({"job": 3, "plan": plan})).is_none());
        let j = jobs.for_package("fake:space-blaster").unwrap();
        assert_eq!((j.state.as_str(), j.progress), ("queued", -1.0));
        assert_eq!(j.title(), "Install space-blaster");
        jobs.event("pkg.job.started", &json!({"job": 3}));
        jobs.event("pkg.job.progress", &json!({"job": 3, "percent": 40.0, "message": "downloading"}));
        let j = jobs.for_package("fake:space-blaster").unwrap();
        assert_eq!(busy_text(j), "40% · downloading");
        assert_eq!(jobs.active(), 1);
        let done = jobs
            .event(
                "pkg.job.finished",
                &json!({"job": 3, "outcome": {"success": false, "cancelled": false, "exit_code": 1}}),
            )
            .unwrap();
        assert_eq!((done.state.as_str(), done.message.as_str()), ("failed", "exit code 1"));
        assert!(jobs.for_package("fake:space-blaster").is_none());
        assert_eq!(jobs.rows().len(), 1);

        // An upgrade of everything covers every package of its backend.
        let all = json!({"backend": "pacman", "operation": {"op": "upgrade", "packages": null}});
        jobs.event("pkg.job.queued", &json!({"job": 4, "plan": all}));
        assert!(jobs.for_package("pacman:linux").is_some());
        assert!(jobs.for_package("aur:x").is_none());
        assert_eq!(jobs.rows()[0].title(), "Update everything (pacman)");

        for i in 10..40 {
            jobs.event("pkg.job.queued", &json!({"job": i, "plan": plan}));
            jobs.event("pkg.job.finished", &json!({"job": i, "outcome": {"success": true}}));
        }
        assert!(jobs.rows().len() <= KEEP_FINISHED + 1);

        let mut loaded = Jobs::default();
        loaded.load(&json!([{"job": 9, "backend": "fake", "operation": {"op": "remove", "packages": ["neon-hello"]}, "state": "running", "progress": {"percent": 50.0, "message": "removing"}}]));
        let j = loaded.for_package("fake:neon-hello").unwrap();
        assert_eq!((j.progress, j.message.as_str()), (0.5, "removing"));
    }
}

//! NeonBoard: the message board's store.
//!
//! Each day holds memos (written by people), notices (from the system and
//! applications) and how long each application was used. Everything lives
//! in one JSON file next to the installed packs (`board.json`), written
//! whenever it changes; days older than `board.keep_days` are dropped.

use neontv_assets::clock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Longest memo or notice text kept.
pub const MAX_TEXT: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Memo,
    Notice,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    /// Local day, `YYYY-MM-DD`.
    pub day: String,
    pub time_ms: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub text: String,
    /// Memo paper colour (`#rrggbb`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    /// What a notice is about (an application or `neontv`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// The profile that wrote a memo.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default)]
    pub read: bool,
}

/// A new entry (id, day and time are filled in).
#[derive(Clone, Debug, Default)]
pub struct New {
    pub kind: Option<Kind>,
    pub day: Option<String>,
    pub title: String,
    pub text: String,
    pub color: String,
    pub app: String,
    pub icon: String,
    pub author: String,
    pub read: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    entries: Vec<Entry>,
    /// Day → application → seconds in use.
    #[serde(default)]
    activity: BTreeMap<String, BTreeMap<String, u64>>,
    /// Application → the name to show.
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub struct Board {
    data: Data,
    path: Option<PathBuf>,
}

fn clip(s: &str) -> String {
    s.trim().chars().take(MAX_TEXT).collect()
}

impl Board {
    /// The board saved at `path` (empty when missing or unreadable).
    pub fn load(path: PathBuf) -> Self {
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("{}: {e}; starting an empty board", path.display());
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        Self { data, path: Some(path) }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&self.data)?)?;
            std::fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            tracing::warn!("cannot save the board to {}: {e}", path.display());
        }
    }

    /// Add a memo or notice.
    pub fn post(&mut self, n: New, now_ms: u64) -> Result<Entry, String> {
        let text = clip(&n.text);
        if text.is_empty() && n.title.trim().is_empty() {
            return Err("nothing to post".into());
        }
        let day = match n.day {
            Some(d) => {
                let (y, m, dd) = clock::parse_day(&d).ok_or_else(|| format!("{d:?} is not a day (YYYY-MM-DD)"))?;
                clock::day_key(y, m, dd)
            }
            None => clock::today(),
        };
        let color = n.color.trim().to_owned();
        if !color.is_empty() && color.parse::<neontv_config::types::Color>().is_err() {
            return Err(format!("{color:?} is not a colour"));
        }
        self.data.next_id += 1;
        let kind = n.kind.unwrap_or(Kind::Memo);
        let e = Entry {
            id: self.data.next_id,
            kind,
            day,
            time_ms: now_ms,
            title: clip(&n.title),
            text,
            color,
            app: n.app,
            icon: n.icon,
            author: n.author,
            // Your own memos are read.
            read: n.read || kind == Kind::Memo,
        };
        self.data.entries.push(e.clone());
        self.save();
        Ok(e)
    }

    pub fn get(&self, id: u64) -> Option<&Entry> {
        self.data.entries.iter().find(|e| e.id == id)
    }

    pub fn delete(&mut self, id: u64) -> Option<Entry> {
        let i = self.data.entries.iter().position(|e| e.id == id)?;
        let e = self.data.entries.remove(i);
        self.save();
        Some(e)
    }

    /// Mark entries read: these ids, a day's, or everything. The number
    /// changed.
    pub fn mark_read(&mut self, ids: &[u64], day: Option<&str>) -> usize {
        let mut n = 0;
        for e in &mut self.data.entries {
            let hit = if !ids.is_empty() { ids.contains(&e.id) } else { day.is_none_or(|d| e.day == d) };
            if hit && !e.read {
                e.read = true;
                n += 1;
            }
        }
        if n > 0 {
            self.save();
        }
        n
    }

    pub fn unread(&self) -> usize {
        self.data.entries.iter().filter(|e| !e.read).count()
    }

    /// Count `seconds` of use of `app` on `day`.
    pub fn track(&mut self, day: &str, app: &str, label: &str, seconds: u64) {
        if app.is_empty() || seconds == 0 {
            return;
        }
        *self.data.activity.entry(day.to_owned()).or_default().entry(app.to_owned()).or_default() += seconds;
        if !label.is_empty() {
            self.data.labels.insert(app.to_owned(), label.to_owned());
        }
        self.save();
    }

    fn label(&self, app: &str) -> String {
        self.data.labels.get(app).cloned().unwrap_or_else(|| app.to_owned())
    }

    /// Everything on a day.
    pub fn day(&self, day: &str) -> Value {
        let mut entries: Vec<&Entry> = self.data.entries.iter().filter(|e| e.day == day).collect();
        entries.sort_by_key(|e| std::cmp::Reverse((e.time_ms, e.id)));
        let mut activity: Vec<(&String, &u64)> =
            self.data.activity.get(day).map(|a| a.iter().collect()).unwrap_or_default();
        activity.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let total: u64 = activity.iter().map(|(_, s)| **s).sum();
        let title = clock::parse_day(day).map(|(y, m, d)| clock::long_day(y, m, d)).unwrap_or_default();
        json!({
            "day": day,
            "title": title,
            "today": day == clock::today(),
            "entries": entries,
            "activity": activity.iter().map(|(app, s)| json!({"app": app, "label": self.label(app), "seconds": s})).collect::<Vec<_>>(),
            "active_s": total,
            "unread": entries.iter().filter(|e| !e.read).count(),
        })
    }

    /// A month at a glance: the days with something on them.
    pub fn month(&self, year: i32, month: u32) -> Value {
        let prefix = format!("{year:04}-{month:02}-");
        let mut days: BTreeMap<String, (usize, usize, usize, u64)> = BTreeMap::new();
        for e in self.data.entries.iter().filter(|e| e.day.starts_with(&prefix)) {
            let d = days.entry(e.day.clone()).or_default();
            match e.kind {
                Kind::Memo => d.0 += 1,
                Kind::Notice => d.1 += 1,
            }
            if !e.read {
                d.2 += 1;
            }
        }
        for (day, apps) in self.data.activity.range(prefix.clone()..) {
            if !day.starts_with(&prefix) {
                break;
            }
            days.entry(day.clone()).or_default().3 = apps.values().sum();
        }
        json!({
            "month": format!("{year:04}-{month:02}"),
            "title": format!("{} {year}", clock::month_name(month)),
            "first_weekday": clock::weekday(year, month, 1),
            "days_in_month": clock::days_in_month(year, month),
            "today": clock::today(),
            "days": days.iter().map(|(day, (memos, notices, unread, active))| json!({
                "day": day, "memos": memos, "notices": notices, "unread": unread, "active_s": active,
            })).collect::<Vec<_>>(),
        })
    }

    /// Drop days older than `keep_days` before `today`.
    pub fn prune(&mut self, today: &str, keep_days: u32) {
        let Some((y, m, d)) = clock::parse_day(today) else { return };
        let (cy, cm, cd) = clock::from_day_number(clock::day_number(y, m, d) - i64::from(keep_days));
        let cutoff = clock::day_key(cy, cm, cd);
        let before = (self.data.entries.len(), self.data.activity.len());
        self.data.entries.retain(|e| e.day >= cutoff);
        self.data.activity.retain(|day, _| *day >= cutoff);
        if before != (self.data.entries.len(), self.data.activity.len()) {
            self.save();
        }
    }
}

/// The notice an event deserves, if any (title, text, read).
pub fn notice_for(topic: &str, data: &Value, job: Option<&Value>) -> Option<(String, String, bool)> {
    match topic {
        "boot.done" => {
            let ok = data["ok"] == true;
            let secs = data["duration_ms"].as_f64().map(|ms| format!(" ({:.1} s)", ms / 1000.0)).unwrap_or_default();
            let mut text = format!("{}{secs}", data["summary"].as_str().unwrap_or("Started."));
            for p in data["problems"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                text.push_str("\n• ");
                text.push_str(p);
            }
            Some(("NeonTV started".into(), text, ok))
        }
        "pkg.job.finished" => {
            let o = &data["outcome"];
            if o["cancelled"] == true {
                return None;
            }
            let op = job.map(|j| &j["operation"]);
            let verb = op.and_then(|o| o["op"].as_str()).unwrap_or("change").to_owned();
            let names: Vec<&str> =
                op.and_then(|o| o["packages"].as_array()).into_iter().flatten().filter_map(Value::as_str).collect();
            let what = if names.is_empty() { "everything".to_owned() } else { names.join(", ") };
            let (title, text) = match (o["success"] == true, verb.as_str()) {
                (true, "install") => ("Installed", what),
                (true, "remove") => ("Removed", what),
                (true, "upgrade") => ("Updated", what),
                (true, _) => ("Done", what),
                (false, v) => {
                    let err = o["error"].as_str().map(|e| format!(": {e}")).unwrap_or_default();
                    return Some(("Homebrew Store".into(), format!("Could not {v} {what}{err}"), false));
                }
            };
            Some(("Homebrew Store".into(), format!("{title} {text}"), false))
        }
        "config.error" => {
            let msg = data["message"].as_str().or(data["error"].as_str()).unwrap_or("the configuration has an error");
            Some(("Configuration".into(), msg.to_owned(), false))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memo(text: &str, day: &str) -> New {
        New { text: text.into(), day: Some(day.into()), ..New::default() }
    }

    #[test]
    fn posting_reading_and_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.json");
        let mut b = Board::load(path.clone());
        let a = b.post(memo("Buy milk", "2026-12-02"), 1000).unwrap();
        assert_eq!((a.id, a.kind, a.read), (1, Kind::Memo, true));
        let n = b
            .post(
                New {
                    kind: Some(Kind::Notice),
                    title: "Store".into(),
                    text: "Installed x".into(),
                    day: Some("2026-12-02".into()),
                    ..New::default()
                },
                2000,
            )
            .unwrap();
        assert!(!n.read);
        assert_eq!(b.unread(), 1);
        assert!(b.post(memo("  ", "2026-12-02"), 0).is_err());
        assert!(b.post(memo("x", "2026-02-30"), 0).is_err());
        assert!(b.post(New { color: "blue-ish".into(), ..memo("x", "2026-12-02") }, 0).is_err());
        b.track("2026-12-02", "terminal", "Terminal", 30);
        b.track("2026-12-02", "terminal", "", 30);
        b.track("2026-12-02", "store", "Homebrew Store", 90);
        b.post(memo("Later", "2026-12-15"), 3000).unwrap();

        // Reloaded from the file.
        let b2 = Board::load(path);
        let day = b2.day("2026-12-02");
        assert_eq!(day["title"], "Wednesday 2 December 2026");
        assert_eq!(day["entries"][0]["id"], 2, "newest first");
        assert_eq!(day["unread"], 1);
        assert_eq!(day["active_s"], 150);
        assert_eq!(day["activity"][0], json!({"app": "store", "label": "Homebrew Store", "seconds": 90}));
        assert_eq!(day["activity"][1]["label"], "Terminal");
        let month = b2.month(2026, 12);
        assert_eq!(month["title"], "December 2026");
        assert_eq!(month["first_weekday"], 2, "1 December 2026 is a Tuesday");
        assert_eq!(month["days_in_month"], 31);
        let days = month["days"].as_array().unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0], json!({"day": "2026-12-02", "memos": 1, "notices": 1, "unread": 1, "active_s": 150}));

        assert_eq!(b.mark_read(&[], Some("2026-12-02")), 1);
        assert_eq!(b.unread(), 0);
        assert_eq!(b.delete(1).map(|e| e.text), Some("Buy milk".into()));
        assert!(b.delete(1).is_none());
        b.prune("2026-12-20", 10);
        assert_eq!(b.month(2026, 12)["days"].as_array().unwrap().len(), 1, "only the 15th is kept");
    }

    #[test]
    fn notices_from_events() {
        let (t, text, read) =
            notice_for("boot.done", &json!({"ok": false, "summary": "Started with 1 warning.", "duration_ms": 3200, "problems": ["Sound: off"]}), None)
                .unwrap();
        assert_eq!(t, "NeonTV started");
        assert_eq!(text, "Started with 1 warning. (3.2 s)\n• Sound: off");
        assert!(!read);
        let job = json!({"operation": {"op": "install", "packages": ["firefox", "vlc"]}});
        let ok = json!({"outcome": {"success": true, "cancelled": false}});
        assert_eq!(notice_for("pkg.job.finished", &ok, Some(&job)).unwrap().1, "Installed firefox, vlc");
        let bad = json!({"outcome": {"success": false, "cancelled": false, "error": "exit 1"}});
        assert_eq!(
            notice_for("pkg.job.finished", &bad, Some(&job)).unwrap().1,
            "Could not install firefox, vlc: exit 1"
        );
        let cancelled = json!({"outcome": {"success": false, "cancelled": true}});
        assert!(notice_for("pkg.job.finished", &cancelled, Some(&job)).is_none());
        assert!(notice_for("grid.hover", &Value::Null, None).is_none());
    }
}
